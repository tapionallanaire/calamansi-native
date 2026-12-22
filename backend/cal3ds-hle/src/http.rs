// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/http. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-http`: http:C client service with client certificates and URL replacement.
//!
//! A session made with `Initialize` opens contexts, one for each request. Another session is then bound to a context with
//! `InitializeConnectionSession`, and most commands only work there. Each request runs on a thread of its own
//! ([`transfer`]), and commands that wait for it do so on a worker.
//!
//! The client certificate of the console comes from the NAND of the user, with the key from the key file. The C++ has a
//! copy built in, which is not in this repository: without the console's files a request that asks for it is refused.
//!
//! What differs from the C++:
//!
//! - `SendPostDataBinary` works like the other two: a request that has begun waits for its data. The C++ has the check the
//!   wrong way round and refuses it exactly then.
//! - A request in chunks always waits for `NotifyFinishSendPostData`, also if it has data before it begins or is no POST.
//!   The C++ starts it, then refuses that command, and the request never ends. That is also why no thread has to wait for
//!   the data. Raw parts are sent in the order in which they came, not sorted.
//! - `OpenClientCertContext` takes the key from the buffer of the key, and the certificate of the console is found again if
//!   it is open already.
//! - The headers of a response keep their order, and their `%41` stays what it is. A body that is compressed reaches the
//!   program as it was sent. The library of the C++ gives up there, because it is built without zlib.
//! - `CloseContext` on a session that is bound to a context is an error. The C++ ends the program.
//! - In a frame of Run-Ahead that may be thrown away a context is not touched, see [`put_off`]. A rollback keeps the
//!   contexts; only a state from a file loses them.

mod pattern;
mod rules;
#[cfg(test)]
mod tests;
mod transfer;

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError,
    StateMode, StateReader, StateWriter,
};
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::split_url;
use cal3ds_common::speculation;
use cal3ds_fs::aes_keys::{Key, keys, slot};
use cal3ds_fs::ncch_archive::read_shared_romfs;
use cal3ds_fs::romfs_file;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, Target};
use cal3ds_kernel::ipc::{Lane, MappedBuffer, Request, Wake};
use rules::Rules;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use transfer::{Body, Certificate, Header, Job, Response, Transfer, state};

const fn error(description: u32, summary: ErrorSummary) -> ResultCode {
    ResultCode::new(description, ErrorModule::HTTP, summary, ErrorLevel::Permanent)
}
/// 0xD8A0A066: the session is initialized already or not yet, or bound to another context.
const STATE_ERROR: ResultCode = error(102, ErrorSummary::InvalidState);
/// 0xD960A3F4
const NOT_IMPLEMENTED: ResultCode = error(1012, ErrorSummary::Internal);
/// 0xD8A0A0CB
const TOO_MANY_CLIENT_CERTS: ResultCode = error(203, ErrorSummary::InvalidState);
/// 0xD8A0A028
const HEADER_NOT_FOUND: ResultCode = error(40, ErrorSummary::InvalidState);
/// 0xD840A02B: there is more.
const BUFFER_TOO_SMALL: ResultCode = error(43, ErrorSummary::WouldBlock);
/// 0xD8E0B839
const WRONG_CERT_ID: ResultCode =
    ResultCode::new(57, ErrorModule::SSL, ErrorSummary::InvalidArgument, ErrorLevel::Permanent);
/// 0xD8A0A0C9
const WRONG_CERT_HANDLE: ResultCode = error(201, ErrorSummary::InvalidState);
/// 0xD8A0A03D
const CERT_ALREADY_SET: ResultCode = error(61, ErrorSummary::InvalidState);
/// 0xD8A0A032: raw and other data do not mix, and none of it is added to a request in chunks.
const INCOMPATIBLE_ADD_POST_DATA: ResultCode = error(50, ErrorSummary::InvalidState);
/// 0xD8A0A064
const CONTEXT_NOT_FOUND: ResultCode = error(100, ErrorSummary::InvalidState);
/// 0xD820A069
const TIMEOUT: ResultCode = error(105, ErrorSummary::NothingHappened);
/// 0xD8A0A01A
const TOO_MANY_CONTEXTS: ResultCode = error(26, ErrorSummary::InvalidState);
/// 0xD8A0A020
const INVALID_REQUEST_METHOD: ResultCode = error(32, ErrorSummary::InvalidState);
/// 0xD8A0A016
const INVALID_REQUEST_STATE: ResultCode = error(22, ErrorSummary::InvalidState);
/// 0xD8A0A035
const INVALID_POST_DATA_ENCODING: ResultCode = error(53, ErrorSummary::InvalidState);
/// 0xD8A0A036
const INCOMPATIBLE_SEND_POST_DATA: ResultCode = error(54, ErrorSummary::InvalidState);

/// For each session.
const MAX_CONTEXTS: u32 = 8;
const MAX_CLIENT_CERTS: u32 = 2;
/// The client certificate of the console.
const DEFAULT_CLIENT_CERT: u32 = 0x40;
/// Has it in its RomFS.
const CLIENT_CERT_TITLE: u64 = 0x0004_001B_0001_0002;

/// `RequestMethod`: 1 to 7.
const METHODS: [&str; 7] = ["GET", "POST", "HEAD", "PUT", "DELETE", "POST", "PUT"];
const POST: u8 = 2;
const PUT: u8 = 4;

/// Each byte as one character. URLs and hosts are bytes that a program has made, and rules are matched with bytes.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}
/// Without the 0 at the end, which its length counts.
fn without_end(mut text: Vec<u8>) -> Vec<u8> {
    text.pop();
    text
}
/// Up to the first 0.
fn text(bytes: &[u8]) -> &[u8] {
    bytes.split(|byte| *byte == 0).next().unwrap_or_default()
}
/// The start of the static buffer that the program says it has filled.
fn part(mut data: Vec<u8>, len: u32) -> Vec<u8> {
    data.truncate(len as usize);
    data
}
fn read(buffer: &MappedBuffer, len: u32) -> KResult<Vec<u8>> {
    // Before memory for a length that cannot be.
    let mut data = vec![0; len.min(buffer.len().saturating_add(1)) as usize];
    buffer.read(0, &mut data)?;
    Ok(data)
}
fn return_buffer(r: &mut Request, code: ResultCode, buffer: &MappedBuffer) -> KResult {
    r.reply(code, 1, 2).mapped(buffer);
    Ok(())
}
fn stub(r: &mut Request, name: &str) -> KResult {
    log::warn!("(STUBBED) {name}, context {}", r.words()[1]);
    r.reply_ok();
    Ok(())
}
/// For commands that change a context or wait for it: neither is in a checkpoint of Run-Ahead. If this frame may be
/// thrown away it is, and the thread sleeps for the rest of it: it is back before the call when the frame is emulated for
/// real.
fn put_off(m: &mut Machine, r: &mut Request) -> bool {
    let is_active = speculation::is_active();
    if is_active {
        speculation::note_abort();
        r.sleep(m, "http:C in Run-Ahead", None, Wake::default());
    }
    is_active
}

#[derive(Default)]
struct Session {
    /// 0 until one of the two commands that initialize it.
    id: u32,
    /// Of the context that it is bound to.
    context: Option<u32>,
    contexts: u32,
    client_certs: u32,
}
struct ClientCert {
    session: u32,
    /// [`DEFAULT_CLIENT_CERT`]
    is_default: bool,
    data: Arc<Certificate>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Encoding {
    /// A form, or one in parts if there is binary data.
    #[default]
    Auto,
    Form,
    Multipart,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Chunks {
    #[default]
    Form,
    Multipart,
    Raw,
}
struct Param {
    name: Vec<u8>,
    value: Vec<u8>,
    is_binary: bool,
}
/// What a request is made of. It does not change any more once the request has started.
#[derive(Default)]
struct Context {
    transfer: Arc<Transfer>,
    url: String,
    method: u8,
    headers: Vec<Header>,
    params: Vec<Param>,
    raw: Vec<u8>,
    has_data: bool,
    encoding: Encoding,
    /// The body is sent in chunks of this kind.
    chunks: Option<Chunks>,
    /// Sent as `Content-Length` with raw chunks, unless 0.
    chunked_length: u32,
    /// Begun, but its data is not complete.
    pending: bool,
    uses_default_cert: bool,
    client_cert: Option<u32>,
}

/// For a body in parts, with a boundary that no other request has.
fn boundary() -> String {
    const CHARS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut random = [0; 16];
    getrandom::fill(&mut random).expect("the system has random numbers");
    let random = random.map(|byte| char::from(CHARS[usize::from(byte) % CHARS.len()]));
    format!("--cpp-httplib-multipart-data-{}", String::from_iter(random))
}
impl Context {
    fn has_started(&self) -> bool {
        self.transfer.state() != state::NOT_STARTED
    }
    /// Sorted by name, as the map of the C++ has them.
    fn sorted(&self) -> Vec<&Param> {
        let mut params: Vec<&Param> = self.params.iter().collect();
        params.sort_by(|a, b| a.name.cmp(&b.name));
        params
    }
    /// `name=value` with `&` between them, in pieces. The names are not escaped, except for `*`.
    fn form(&self) -> Vec<Vec<u8>> {
        let mut pieces = Vec::new();
        for param in self.sorted() {
            if !pieces.is_empty() {
                pieces.push(b"&".to_vec());
            }
            let mut piece = Vec::new();
            for byte in &param.name {
                piece.extend(if *byte == b'*' { &b"%2A"[..] } else { std::slice::from_ref(byte) });
            }
            piece.push(b'=');
            for byte in &param.value {
                match byte {
                    b'-' | b'_' | b'.' | b'!' | b'~' | b'\'' | b'(' | b')' => piece.push(*byte),
                    byte if byte.is_ascii_alphanumeric() => piece.push(*byte),
                    byte => piece.extend(format!("%{byte:02X}").bytes()),
                }
            }
            pieces.push(piece);
        }
        pieces
    }
    fn multipart(&self, boundary: &str) -> Vec<Vec<u8>> {
        let part = |param: &&Param| {
            let mut piece = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"").into_bytes();
            piece.extend(&param.name);
            // TODO of the C++: the console also sends `Content-Transfer-Encoding: binary` with binary data.
            let kind: &[u8] = if param.is_binary { b"Content-Type: application/octet-stream\r\n" } else { b"" };
            piece.extend([b"\"\r\n", kind, b"\r\n", &param.value, b"\r\n"].concat());
            piece
        };
        let end = format!("--{boundary}--\r\n").into_bytes();
        self.sorted().iter().map(part).chain([end]).collect()
    }
    /// `MakeRequest` up to the connection. `None` if the URL has no host.
    fn job(&mut self, rules: rules::List, certificate: Option<Arc<Certificate>>) -> Option<Job> {
        let url = split_url(&self.url)?;
        let mut headers = std::mem::take(&mut self.headers);
        let mut content_type = |value: String| headers.push((b"Content-Type".to_vec(), value.into_bytes()));
        let boundary = boundary();
        let multipart_type = || format!("multipart/form-data; boundary={boundary}");
        let body = match self.chunks {
            None => {
                let says_length = matches!(self.method, POST | PUT);
                let mut data = std::mem::take(&mut self.raw);
                let has_binary = self.params.iter().any(|param| param.is_binary);
                let encoding = match self.encoding {
                    Encoding::Auto if self.params.is_empty() => Encoding::Auto,
                    Encoding::Auto if has_binary => Encoding::Multipart,
                    Encoding::Auto => Encoding::Form,
                    chosen => chosen,
                };
                match encoding {
                    _ if !says_length => {}
                    Encoding::Auto => {}
                    Encoding::Form => {
                        content_type("application/x-www-form-urlencoded".into());
                        data = self.form().concat();
                    }
                    Encoding::Multipart => {
                        content_type(multipart_type());
                        data = self.multipart(&boundary).concat();
                    }
                }
                Body::Whole { data, says_length }
            }
            Some(Chunks::Form) => Body::Chunks(self.form()),
            Some(Chunks::Multipart) => {
                content_type(multipart_type());
                Body::Chunks(self.multipart(&boundary))
            }
            Some(Chunks::Raw) => {
                if self.chunked_length > 0 {
                    headers.push((b"Content-Length".to_vec(), self.chunked_length.to_string().into_bytes()));
                }
                Body::Chunks(self.params.drain(..).map(|param| param.value).collect())
            }
        };
        let certificate = certificate.filter(|_| url.https);
        let method = METHODS[usize::from(self.method) - 1];
        Some(Job { method, url, rules, headers, body, certificate })
    }
}

pub struct Http {
    /// Which the program gives with `Initialize`, for data of a POST. Nobody reads it.
    shared_memory: Option<KRef>,
    sessions: BTreeMap<ObjId, Session>,
    last_session: u32,
    contexts: BTreeMap<u32, Context>,
    last_context: u32,
    /// Contexts that were open when a state was saved. A load does not bring them back, but closing one still frees its
    /// place in the session.
    lost_contexts: BTreeSet<u32>,
    client_certs: BTreeMap<u32, ClientCert>,
    last_client_cert: u32,
    /// Of the console.
    own_cert: Option<Arc<Certificate>>,
    rules: Rules,
}
impl Module for Http {
    const NAME: &'static str = "HTTP";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "http:C", kind: PortKind::Service, max_sessions: 32, commands: HTTP_C }];

    fn create(m: &mut Machine) -> Self {
        Self {
            shared_memory: None,
            sessions: BTreeMap::new(),
            last_session: 0,
            contexts: BTreeMap::new(),
            last_context: 0,
            lost_contexts: BTreeSet::new(),
            client_certs: BTreeMap::new(),
            last_client_cert: 0,
            own_cert: console_certificate(&m.dirs, keys().normal(slot::SSL)).map(Arc::new),
            rules: Rules::default(),
        }
    }
    fn connected(&mut self, _: &mut Machine, _: Target, session: ObjId) {
        self.sessions.insert(session, Session::default());
    }
    /// Its contexts stay, as in the C++: any session may close them.
    fn closed(&mut self, _: &mut Machine, _: Target, session: ObjId) {
        self.sessions.remove(&session);
    }
}
impl Drop for Http {
    /// The threads end by themselves.
    fn drop(&mut self) {
        self.contexts.values().for_each(|context| context.transfer.cancel());
    }
}

fn console_certificate(dirs: &UserDirs, key: Option<Key>) -> Option<Certificate> {
    let Some(key) = key else {
        log::error!("The normal key of slot 0x0D is missing, so there is no client certificate");
        return None;
    };
    let romfs = read_shared_romfs(dirs, CLIENT_CERT_TITLE)
        .inspect_err(|_| log::error!("The title with the client certificate is not installed"))
        .ok()?;
    certificate_in(&romfs, &key)
}
/// `ctr-common-1`: two files, each an initialization vector and then what is encrypted.
fn certificate_in(romfs: &[u8], key: &Key) -> Option<Certificate> {
    let file = |name: &str| {
        let content = romfs_file::find(romfs, &[name]).and_then(|file| decrypt(key, file));
        if content.is_none() {
            log::error!("{name} is missing or damaged");
        }
        content
    };
    Some(Certificate { certificate: file("ctr-common-1-cert.bin")?, key: file("ctr-common-1-key.bin")? })
}
fn decrypt(key: &Key, file: &[u8]) -> Option<Vec<u8>> {
    let (iv, data) = file.split_first_chunk::<16>()?;
    let cipher = cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into());
    let mut data = data.to_vec();
    let len = cipher.decrypt_padded_mut::<NoPadding>(&mut data).ok()?.len();
    (len != 0).then_some(data)
}

impl State for Http {
    /// Not the requests themselves. The certificate of the console is not in it either, only that somebody has it open.
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"HTTP", 1, |w| {
            w.pod(&[self.last_session, self.last_context, self.last_client_cert]);
            w.object(self.shared_memory.as_ref());
            w.pod(&(self.sessions.len() as u32));
            for (id, session) in &self.sessions {
                w.pod(id);
                w.pod(&[session.id, session.context.unwrap_or(0), session.contexts, session.client_certs]);
            }
            w.pod(&(self.client_certs.len() as u32));
            for (handle, cert) in &self.client_certs {
                w.pod(&[*handle, cert.session]);
                w.flag(cert.is_default);
                if !cert.is_default {
                    w.slice(&cert.data.certificate);
                    w.slice(&cert.data.key);
                }
            }
            let open: Vec<u32> = self.contexts.keys().chain(&self.lost_contexts).copied().collect();
            w.slice(&open);
        });
    }
    /// Run-Ahead goes back to a moment at which its contexts were there already: nothing that was put off since has touched
    /// them.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let keeps = r.mode() == StateMode::RunAhead;
        r.section(*b"HTTP", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let counters = r.pod::<[u32; 3]>()?;
            let shared_memory = r.object()?;
            let mut sessions = BTreeMap::new();
            for _ in 0..r.pod::<u32>()? {
                let key = r.pod()?;
                let [id, context, contexts, client_certs] = r.pod()?;
                sessions
                    .insert(key, Session { id, context: (context != 0).then_some(context), contexts, client_certs });
            }
            let mut client_certs = BTreeMap::new();
            for _ in 0..r.pod::<u32>()? {
                let [handle, session] = r.pod()?;
                let is_default = r.flag()?;
                let data = if is_default {
                    self.own_cert.clone().unwrap_or_default()
                } else {
                    Arc::new(Certificate { certificate: r.vec()?, key: r.vec()? })
                };
                client_certs.insert(handle, ClientCert { session, is_default, data });
            }
            let mut open: BTreeSet<u32> = r.vec()?.into_iter().collect();
            // Only now, so that a damaged state changes nothing.
            [self.last_session, self.last_context, self.last_client_cert] = counters;
            (self.shared_memory, self.sessions, self.client_certs) = (shared_memory, sessions, client_certs);
            self.contexts.retain(|handle, context| {
                let stays = keeps && open.remove(handle);
                if !stays {
                    context.transfer.cancel();
                }
                stays
            });
            self.lost_contexts = open;
            Ok(())
        })
    }
}

static HTTP_C: &[Command<Http>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Http::initialize) },
    Command { id: 0x0002, name: "CreateContext", run: Some(Http::create_context) },
    Command { id: 0x0003, name: "CloseContext", run: Some(Http::close_context) },
    Command { id: 0x0004, name: "CancelConnection", run: Some(Http::cancel_connection) },
    Command { id: 0x0005, name: "GetRequestState", run: Some(Http::get_request_state) },
    Command { id: 0x0006, name: "GetDownloadSizeState", run: Some(Http::get_download_size_state) },
    Command { id: 0x0007, name: "GetRequestError", run: None },
    Command { id: 0x0008, name: "InitializeConnectionSession", run: Some(Http::initialize_connection_session) },
    Command { id: 0x0009, name: "BeginRequest", run: Some(Http::begin_request) },
    Command { id: 0x000A, name: "BeginRequestAsync", run: Some(Http::begin_request) },
    Command { id: 0x000B, name: "ReceiveData", run: Some(|http, m, r| http.receive_data(m, r, false)) },
    Command { id: 0x000C, name: "ReceiveDataTimeout", run: Some(|http, m, r| http.receive_data(m, r, true)) },
    Command { id: 0x000D, name: "SetProxy", run: None },
    Command { id: 0x000E, name: "SetProxyDefault", run: Some(|_, _, r| stub(r, "SetProxyDefault")) },
    Command { id: 0x000F, name: "SetBasicAuthorization", run: None },
    Command { id: 0x0010, name: "SetSocketBufferSize", run: None },
    Command { id: 0x0011, name: "AddRequestHeader", run: Some(Http::add_request_header) },
    Command { id: 0x0012, name: "AddPostDataAscii", run: Some(|http, m, r| http.add_form_data(m, r, false)) },
    Command { id: 0x0013, name: "AddPostDataBinary", run: Some(|http, m, r| http.add_form_data(m, r, true)) },
    Command { id: 0x0014, name: "AddPostDataRaw", run: Some(Http::add_post_data_raw) },
    Command { id: 0x0015, name: "SetPostDataType", run: Some(|http, m, r| http.set_post_data_type(m, r, false)) },
    Command { id: 0x0016, name: "SendPostDataAscii", run: Some(|http, m, r| http.send_form_data(m, r, false, false)) },
    Command {
        id: 0x0017,
        name: "SendPostDataAsciiTimeout",
        run: Some(|http, m, r| http.send_form_data(m, r, false, true)),
    },
    Command { id: 0x0018, name: "SendPostDataBinary", run: Some(|http, m, r| http.send_form_data(m, r, true, false)) },
    Command {
        id: 0x0019,
        name: "SendPostDataBinaryTimeout",
        run: Some(|http, m, r| http.send_form_data(m, r, true, true)),
    },
    Command { id: 0x001A, name: "SendPostDataRaw", run: Some(|http, m, r| http.send_post_data_raw(m, r, false)) },
    Command { id: 0x001B, name: "SendPostDataRawTimeout", run: Some(|http, m, r| http.send_post_data_raw(m, r, true)) },
    Command { id: 0x001C, name: "SetPostDataEncoding", run: Some(Http::set_post_data_encoding) },
    Command { id: 0x001D, name: "NotifyFinishSendPostData", run: Some(Http::notify_finish_send_post_data) },
    Command { id: 0x001E, name: "GetResponseHeader", run: Some(|http, m, r| http.get_response_header(m, r, false)) },
    Command {
        id: 0x001F,
        name: "GetResponseHeaderTimeout",
        run: Some(|http, m, r| http.get_response_header(m, r, true)),
    },
    Command { id: 0x0020, name: "GetResponseData", run: Some(|http, m, r| http.get_response_data(m, r, false)) },
    Command { id: 0x0021, name: "GetResponseDataTimeout", run: Some(|http, m, r| http.get_response_data(m, r, true)) },
    Command {
        id: 0x0022,
        name: "GetResponseStatusCode",
        run: Some(|http, m, r| http.get_response_status_code(m, r, false)),
    },
    Command {
        id: 0x0023,
        name: "GetResponseStatusCodeTimeout",
        run: Some(|http, m, r| http.get_response_status_code(m, r, true)),
    },
    Command { id: 0x0024, name: "AddTrustedRootCA", run: Some(Http::add_trusted_root_ca) },
    Command { id: 0x0025, name: "AddDefaultCert", run: Some(|_, _, r| stub(r, "AddDefaultCert")) },
    Command { id: 0x0026, name: "SelectRootCertChain", run: None },
    Command { id: 0x0027, name: "SetClientCert", run: None },
    Command { id: 0x0028, name: "SetDefaultClientCert", run: Some(Http::set_default_client_cert) },
    Command { id: 0x0029, name: "SetClientCertContext", run: Some(Http::set_client_cert_context) },
    Command { id: 0x002A, name: "GetSSLError", run: Some(Http::get_ssl_error) },
    Command { id: 0x002B, name: "SetSSLOpt", run: Some(|_, _, r| stub(r, "SetSSLOpt")) },
    Command { id: 0x002C, name: "SetSSLClearOpt", run: None },
    Command { id: 0x002D, name: "CreateRootCertChain", run: None },
    Command { id: 0x002E, name: "DestroyRootCertChain", run: None },
    Command { id: 0x002F, name: "RootCertChainAddCert", run: None },
    Command { id: 0x0030, name: "RootCertChainAddDefaultCert", run: None },
    Command { id: 0x0031, name: "RootCertChainRemoveCert", run: None },
    Command { id: 0x0032, name: "OpenClientCertContext", run: Some(Http::open_client_cert_context) },
    Command { id: 0x0033, name: "OpenDefaultClientCertContext", run: Some(Http::open_default_client_cert_context) },
    Command { id: 0x0034, name: "CloseClientCertContext", run: Some(Http::close_client_cert_context) },
    Command { id: 0x0035, name: "SetDefaultProxy", run: None },
    Command { id: 0x0036, name: "ClearDNSCache", run: None },
    Command { id: 0x0037, name: "SetKeepAlive", run: Some(|_, _, r| stub(r, "SetKeepAlive")) },
    Command { id: 0x0038, name: "SetPostDataTypeSize", run: Some(|http, m, r| http.set_post_data_type(m, r, true)) },
    Command { id: 0x0039, name: "Finalize", run: Some(Http::finalize) },
    Command { id: 0x0C00, name: "RegisterURLReplacement", run: Some(Http::register_url_replacement) },
    Command { id: 0x0C01, name: "UnregisterURLReplacement", run: Some(Http::unregister_url_replacement) },
];

// Handlers of the table above.
impl Http {
    /// Client certificate A and its key, for `ssl:C`. Both are DER with something behind it.
    pub fn client_certificate(&self) -> Option<(&[u8], &[u8])> {
        self.own_cert.as_deref().map(|cert| (&cert.certificate[..], &cert.key[..]))
    }

    fn session(&mut self, r: &Request) -> &mut Session {
        self.sessions.entry(r.session).or_default()
    }
    fn initialized(&mut self, r: &Request) -> KResult<&mut Session> {
        let session = self.session(r);
        if session.id == 0 {
            log::error!("A command on a session that is not initialized");
            return Err(STATE_ERROR);
        }
        Ok(session)
    }
    fn context(&mut self, handle: u32) -> KResult<&mut Context> {
        self.contexts.get_mut(&handle).ok_or_else(|| {
            log::error!("There is no context {handle}");
            CONTEXT_NOT_FOUND
        })
    }
    /// For commands that only work on the session that is bound to the context (`PerformStateChecks`), and change it or
    /// wait for it. `None` if the command is put off.
    fn bound(&mut self, m: &mut Machine, r: &mut Request, handle: u32) -> KResult<Option<&mut Context>> {
        match self.initialized(r)?.context {
            None => {
                log::error!("A command that needs a bound context");
                return Err(NOT_IMPLEMENTED);
            }
            Some(bound) if bound != handle => {
                log::error!("A command for context {handle} on the session of {bound}");
                return Err(STATE_ERROR);
            }
            Some(_) => {}
        }
        let context = self.context(handle)?;
        Ok(if put_off(m, r) { None } else { Some(context) })
    }

    /// Size of the shared memory, process, shared memory. Without a network the console returns 0xD8A0A046.
    fn initialize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        args.pid()?;
        let shared_memory = args.object()?;
        self.shared_memory = shared_memory;
        self.initialize_session(r, None)
    }
    fn initialize_session(&mut self, r: &mut Request, context: Option<u32>) -> KResult {
        if self.session(r).id != 0 {
            log::error!("The session is initialized already");
            return Err(STATE_ERROR);
        }
        if let Some(handle) = context {
            // TODO of the C++: whether it is the process that made the context.
            self.context(handle)?;
        }
        self.last_session += 1;
        let id = self.last_session;
        let session = self.session(r);
        (session.id, session.context) = (id, context);
        r.reply_ok();
        Ok(())
    }
    /// Binds the session to a context.
    fn initialize_connection_session(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        args.pid()?;
        self.initialize_session(r, Some(handle))
    }
    /// Replies with its handle.
    fn create_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, method, buffer) = (args.raw::<u32>()?, args.raw::<u8>()?, args.mapped()?);
        let url = latin1(text(&read(&buffer, size.saturating_sub(1))?));
        log::debug!("CreateContext: method {method}, {url}");
        let session = self.initialized(r)?;
        let refused = if session.context.is_some() {
            Some(NOT_IMPLEMENTED)
        } else if session.contexts >= MAX_CONTEXTS {
            Some(TOO_MANY_CONTEXTS)
        } else if !(1..=METHODS.len()).contains(&usize::from(method)) {
            Some(INVALID_REQUEST_METHOD)
        } else {
            None
        };
        if let Some(code) = refused {
            log::error!("No new context: {code:?}");
            return return_buffer(r, code, &buffer);
        }
        session.contexts += 1;
        self.last_context += 1;
        self.contexts.insert(self.last_context, Context { url, method, ..Context::default() });
        r.reply(ResultCode::SUCCESS, 2, 2).raw(self.last_context).mapped(&buffer);
        Ok(())
    }
    /// Succeeds for one that does not exist, as on the console.
    ///
    /// TODO of the C++: that only the session closes it that made it.
    fn close_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw::<u32>()?;
        if self.initialized(r)?.context.is_some() {
            log::error!("CloseContext on a session that is bound to a context");
            return Err(NOT_IMPLEMENTED);
        }
        if put_off(m, r) {
            return Ok(());
        }
        let context = self.contexts.remove(&handle);
        if context.is_some() || self.lost_contexts.remove(&handle) {
            let session = self.session(r);
            session.contexts = session.contexts.saturating_sub(1);
        } else {
            log::error!("There is no context {handle} to close");
        }
        let Some(context) = context else {
            r.reply_ok();
            return Ok(());
        };
        context.transfer.cancel();
        // The thread of the request may need a while until it notices.
        let work = move |_: &[MappedBuffer]| (context.transfer.wait_for_end(), Duration::ZERO);
        r.run_async(m, Lane::Net, false, work, |_, r, ()| {
            r.reply_ok();
            Ok(())
        });
        Ok(())
    }
    fn cancel_connection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        self.initialized(r)?;
        let context = self.context(handle)?;
        if !put_off(m, r) {
            context.transfer.cancel();
            r.reply_ok();
        }
        Ok(())
    }
    fn get_request_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        self.initialized(r)?;
        let context = self.context(handle)?;
        // The console has sent the headers by then and waits for the data. Here nothing is sent before all of it is there.
        let state = match context.transfer.state() {
            state::NOT_STARTED if context.pending => state::SENDING_REQUEST,
            state => state,
        };
        r.reply(ResultCode::SUCCESS, 2, 0).raw(state);
        Ok(())
    }
    /// Replies with the bytes that the program has, and how many the server says there are.
    fn get_download_size_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        self.initialized(r)?;
        let transfer = &self.context(handle)?.transfer;
        let size = [transfer.copied.load(Ordering::Relaxed), transfer.content_length()];
        r.reply(ResultCode::SUCCESS, 3, 0).raw(size);
        Ok(())
    }

    /// Also for `BeginRequestAsync`. The console has a queue for 8 requests, and only when it is full do the two differ. It
    /// succeeds as well if the request runs already.
    fn begin_request(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        let has_own_cert = self.own_cert.is_some();
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        if context.uses_default_cert && !has_own_cert {
            log::error!("A request needs the client certificate of the console, which is missing");
            return Err(STATE_ERROR);
        }
        if !context.has_started() {
            if context.chunks.is_some() || (context.method == POST && !context.has_data) {
                context.pending = true;
            } else {
                self.start(m, handle)?;
            }
        }
        r.reply_ok();
        Ok(())
    }
    fn start(&mut self, m: &mut Machine, handle: u32) -> KResult {
        let rules = self.rules.list(&m.dirs).clone();
        let context = self.contexts.get_mut(&handle).ok_or(CONTEXT_NOT_FOUND)?;
        let certificate = if context.uses_default_cert {
            self.own_cert.clone()
        } else {
            // One that was closed since does not count.
            context.client_cert.and_then(|cert| Some(self.client_certs.get(&cert)?.data.clone()))
        };
        let job = context.job(rules, certificate);
        context.transfer.start(job);
        Ok(())
    }
    /// The data of the POST is complete.
    fn notify_finish_send_post_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        if context.has_started() || !context.pending || !context.has_data {
            log::error!("NotifyFinishSendPostData for a request that does not wait for data, or has none");
            return Err(INVALID_REQUEST_STATE);
        }
        self.start(m, handle)?;
        r.reply_ok();
        Ok(())
    }

    /// Size, and with `timeout` nanoseconds. [`BUFFER_TOO_SMALL`] says that there is more.
    fn receive_data(&mut self, m: &mut Machine, r: &mut Request, timeout: bool) -> KResult {
        let mut args = r.args();
        let (handle, size) = (args.raw()?, args.raw::<u32>()?);
        let timeout = if timeout { Some(Duration::from_nanos(args.raw()?)) } else { None };
        let buffer = args.mapped()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let (transfer, waiting) = (context.transfer.clone(), context.transfer.clone());
        let work = move |_: &[MappedBuffer]| (waiting.receive(size as usize, timeout), Duration::ZERO);
        r.run_async(m, Lane::Net, false, work, move |_, r, received| {
            let (data, is_last) = received.ok_or(TIMEOUT)?;
            if !data.is_empty() {
                buffer.write(0, &data)?;
            }
            transfer.copied.fetch_add(data.len() as u32, Ordering::Relaxed);
            if !is_last {
                return Err(BUFFER_TOO_SMALL);
            }
            transfer.set_state(state::COMPLETED);
            r.reply_ok();
            Ok(())
        });
        Ok(())
    }
    /// `done` gets the response, or `None` if the time was over first.
    fn with_response(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        handle: u32,
        timeout: Option<Duration>,
        done: impl FnOnce(&mut Request, Option<Response>) -> KResult + Send + 'static,
    ) -> KResult {
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let transfer = context.transfer.clone();
        let work = move |_: &[MappedBuffer]| (transfer.wait_for_response(timeout), Duration::ZERO);
        r.run_async(m, Lane::Net, false, work, |_, r, response| done(r, response));
        Ok(())
    }
    /// Lengths of name and value, and with `timeout` nanoseconds. Replies with the length of the whole value.
    fn get_response_header(&mut self, m: &mut Machine, r: &mut Request, timeout: bool) -> KResult {
        let mut args = r.args();
        let (handle, name_len) = (args.raw()?, args.raw()?);
        args.skip(1);
        let timeout = if timeout { Some(Duration::from_nanos(args.raw()?)) } else { None };
        let mut name = part(args.static_buffer()?, name_len);
        name.truncate(name.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1));
        let buffer = args.mapped()?;
        self.with_response(m, r, handle, timeout, move |r, response| {
            let value = response.as_ref().ok_or(TIMEOUT);
            let value = value.and_then(|response| response.header(&name).ok_or(HEADER_NOT_FOUND));
            let (code, len) = match value {
                Ok(value) => {
                    // What fits, with a 0 behind it.
                    let room = value.len().min((buffer.len() as usize).saturating_sub(1));
                    if !buffer.is_empty() {
                        buffer.write(0, &[&value[..room], &[0]].concat())?;
                    }
                    (ResultCode::SUCCESS, value.len() as u32)
                }
                Err(code) => (code, 0),
            };
            r.reply(code, 2, 2).raw(len).mapped(&buffer);
            Ok(())
        })
    }
    /// All headers as text. Replies with the bytes written.
    fn get_response_data(&mut self, m: &mut Machine, r: &mut Request, timeout: bool) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        args.skip(1);
        let timeout = if timeout { Some(Duration::from_nanos(args.raw()?)) } else { None };
        let buffer = args.mapped()?;
        self.with_response(m, r, handle, timeout, move |r, response| {
            let Some(response) = response else {
                r.reply(TIMEOUT, 2, 0).raw(0u32);
                return Ok(());
            };
            let head = part(response.head(), buffer.len());
            buffer.write(0, &head)?;
            r.reply(ResultCode::SUCCESS, 2, 0).raw(head.len() as u32);
            Ok(())
        })
    }
    /// -1 if there was no response.
    fn get_response_status_code(&mut self, m: &mut Machine, r: &mut Request, timeout: bool) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        let timeout = if timeout { Some(Duration::from_nanos(args.raw()?)) } else { None };
        self.with_response(m, r, handle, timeout, |r, response| {
            let status = response.ok_or(TIMEOUT)?.status;
            r.reply(ResultCode::SUCCESS, 2, 0).raw(status);
            Ok(())
        })
    }

    /// Lengths of name and value.
    fn add_request_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        args.skip(1);
        let (len, name, buffer) = (args.raw::<u32>()?, args.static_buffer()?, args.mapped()?);
        let value = read(&buffer, len.saturating_sub(1))?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let code = if context.has_started() {
            log::error!("A header for a request that runs already");
            INVALID_REQUEST_STATE
        } else {
            context.headers.push((text(&without_end(name)).to_vec(), text(&value).to_vec()));
            ResultCode::SUCCESS
        };
        return_buffer(r, code, &buffer)
    }
    /// The parameters that commands with a name and a value share. Text ends with a 0, which is left out.
    fn form_data(r: &mut Request, is_binary: bool, timeout: bool) -> KResult<(u32, Param, MappedBuffer)> {
        let mut args = r.args();
        let handle = args.raw()?;
        args.skip(1);
        let len = args.raw::<u32>()?;
        // TODO of the C++: the console waits here for the connection.
        args.skip(if timeout { 2 } else { 0 });
        let (name, buffer) = (without_end(args.static_buffer()?), args.mapped()?);
        let value = read(&buffer, if is_binary { len } else { len.saturating_sub(1) })?;
        Ok((handle, Param { name, value, is_binary }, buffer))
    }
    fn add_form_data(&mut self, m: &mut Machine, r: &mut Request, is_binary: bool) -> KResult {
        let (handle, param, buffer) = Self::form_data(r, is_binary, false)?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let code = if context.has_started() {
            INVALID_REQUEST_STATE
        } else if !context.raw.is_empty() || context.chunks.is_some() {
            INCOMPATIBLE_ADD_POST_DATA
        } else {
            context.params.push(param);
            context.has_data = true;
            ResultCode::SUCCESS
        };
        if code.is_error() {
            log::error!("Data for a POST is refused: {code:?}");
        }
        return_buffer(r, code, &buffer)
    }
    fn send_form_data(&mut self, m: &mut Machine, r: &mut Request, is_binary: bool, timeout: bool) -> KResult {
        let (handle, param, buffer) = Self::form_data(r, is_binary, timeout)?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let code = if context.has_started() || context.chunks.is_none() {
            log::error!("A part of a POST that runs already, or is not sent in chunks");
            INVALID_REQUEST_STATE
        } else {
            context.params.push(param);
            context.has_data = true;
            ResultCode::SUCCESS
        };
        return_buffer(r, code, &buffer)
    }
    fn add_post_data_raw(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        args.skip(1);
        let buffer = args.mapped()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let code = if context.has_started() {
            INVALID_REQUEST_STATE
        } else if !context.params.is_empty() || context.chunks.is_some() {
            INCOMPATIBLE_ADD_POST_DATA
        } else {
            context.raw = buffer.read_all()?;
            context.has_data = true;
            ResultCode::SUCCESS
        };
        if code.is_error() {
            log::error!("Raw data for a POST is refused: {code:?}");
        }
        return_buffer(r, code, &buffer)
    }
    fn send_post_data_raw(&mut self, m: &mut Machine, r: &mut Request, timeout: bool) -> KResult {
        let mut args = r.args();
        let handle = args.raw()?;
        args.skip(if timeout { 3 } else { 1 });
        let buffer = args.mapped()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let code = match context.chunks {
            None => INVALID_REQUEST_STATE,
            Some(_) if context.has_started() => INVALID_REQUEST_STATE,
            Some(Chunks::Raw) => {
                context.params.push(Param { name: Vec::new(), value: buffer.read_all()?, is_binary: false });
                context.has_data = true;
                ResultCode::SUCCESS
            }
            Some(_) => INCOMPATIBLE_SEND_POST_DATA,
        };
        if code.is_error() {
            log::error!("A raw part of a POST is refused: {code:?}");
        }
        return_buffer(r, code, &buffer)
    }
    /// The data will be sent in chunks: their kind, and with `has_size` how long all of them are.
    fn set_post_data_type(&mut self, m: &mut Machine, r: &mut Request, has_size: bool) -> KResult {
        let mut args = r.args();
        let (handle, kind) = (args.raw()?, args.raw::<u8>()?);
        let size = if has_size { Some(args.raw::<u32>()?) } else { None };
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        if context.has_started() {
            log::error!("The kind of data for a request that runs already");
            return Err(INVALID_REQUEST_STATE);
        }
        if !context.params.is_empty() || !context.raw.is_empty() {
            log::error!("The kind of data for a request that has some");
            return Err(INCOMPATIBLE_SEND_POST_DATA);
        }
        context.chunks = Some(match kind {
            1 => Chunks::Multipart,
            2 => Chunks::Raw,
            _ => Chunks::Form,
        });
        context.chunked_length = size.unwrap_or(context.chunked_length);
        r.reply_ok();
        Ok(())
    }
    fn set_post_data_encoding(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (handle, encoding) = (args.raw()?, args.raw::<u8>()?);
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        if context.has_started() {
            log::error!("An encoding for a request that runs already");
            return Err(INVALID_REQUEST_STATE);
        }
        let encoding = match encoding {
            0 => Encoding::Auto,
            1 | 2 if !context.raw.is_empty() => {
                log::error!("An encoding for raw data");
                return Err(INCOMPATIBLE_ADD_POST_DATA);
            }
            1 => Encoding::Form,
            2 => Encoding::Multipart,
            _ => {
                log::error!("There is no encoding {encoding}");
                return Err(INVALID_POST_DATA_ENCODING);
            }
        };
        context.encoding = encoding;
        r.reply_ok();
        Ok(())
    }

    /// Servers are not checked, see `transfer::AnyServer`.
    fn add_trusted_root_ca(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let handle = args.raw::<u32>()?;
        args.skip(1);
        let buffer = args.mapped()?;
        log::warn!("(STUBBED) AddTrustedRootCA, context {handle}");
        return_buffer(r, ResultCode::SUCCESS, &buffer)
    }
    fn set_default_client_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [handle, id] = r.args().raw::<[u32; 2]>()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        if id != DEFAULT_CLIENT_CERT {
            return Err(WRONG_CERT_ID);
        }
        context.uses_default_cert = true;
        r.reply_ok();
        Ok(())
    }
    fn set_client_cert_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [handle, cert] = r.args().raw::<[u32; 2]>()?;
        let Some(context) = self.bound(m, r, handle)? else { return Ok(()) };
        let old = context.client_cert;
        let code = if !self.client_certs.contains_key(&cert) {
            WRONG_CERT_HANDLE
        } else if old.is_some_and(|old| self.client_certs.contains_key(&old)) {
            CERT_ALREADY_SET
        } else {
            let context = self.context(handle)?;
            if !context.has_started() {
                context.client_cert = Some(cert);
                r.reply_ok();
                return Ok(());
            }
            INVALID_REQUEST_STATE
        };
        log::error!("Client certificate {cert} for context {handle}: {code:?}");
        Err(code)
    }
    /// The connection is only made with the request, so there is no error to tell of.
    fn get_ssl_error(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw()?;
        log::warn!("(STUBBED) GetSSLError, context {handle}");
        self.context(handle)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }

    /// Whether a session may open one more.
    fn may_open_cert(&mut self, r: &Request) -> KResult<u32> {
        let session = self.initialized(r)?;
        let code = match session.client_certs {
            _ if session.context.is_some() => NOT_IMPLEMENTED,
            MAX_CLIENT_CERTS.. => TOO_MANY_CLIENT_CERTS,
            _ => return Ok(session.id),
        };
        log::error!("No client certificate is opened: {code:?}");
        Err(code)
    }
    fn open_cert(&mut self, r: &Request, cert: ClientCert) -> u32 {
        self.session(r).client_certs += 1;
        self.last_client_cert += 1;
        self.client_certs.insert(self.last_client_cert, cert);
        self.last_client_cert
    }
    /// Sizes of the certificate and of its key. The handle is not in the reply, as in the C++.
    fn open_client_cert_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [cert_len, key_len] = args.raw::<[u32; 2]>()?;
        let (cert, key) = (args.mapped()?, args.mapped()?);
        let code = match self.may_open_cert(r) {
            Ok(session) => {
                let data = Certificate { certificate: read(&cert, cert_len)?, key: read(&key, key_len)? };
                self.open_cert(r, ClientCert { session, is_default: false, data: data.into() });
                ResultCode::SUCCESS
            }
            Err(code) => code,
        };
        r.reply(code, 1, 4).mapped(&cert).mapped(&key);
        Ok(())
    }
    /// Replies with the handle.
    fn open_default_client_cert_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw::<u8>()?;
        let session = self.may_open_cert(r)?;
        if u32::from(id) != DEFAULT_CLIENT_CERT {
            log::error!("There is no client certificate {id:#X}");
            return Err(WRONG_CERT_ID);
        }
        if self.own_cert.is_none() {
            log::error!("The client certificate of the console is missing");
        }
        let open = self.client_certs.iter().find(|(_, cert)| cert.is_default && cert.session == session);
        let open = open.map(|(handle, _)| *handle);
        let handle = open.unwrap_or_else(|| {
            let data = self.own_cert.clone().unwrap_or_default();
            self.open_cert(r, ClientCert { session, is_default: true, data })
        });
        r.reply(ResultCode::SUCCESS, 2, 0).raw(handle);
        Ok(())
    }
    /// Always succeeds, but closes only one of this session.
    fn close_client_cert_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let handle = r.args().raw::<u32>()?;
        let session = self.session(r).id;
        if self.client_certs.get(&handle).is_some_and(|cert| cert.session == session) {
            self.client_certs.remove(&handle);
            self.session(r).client_certs -= 1;
        } else {
            log::error!("This session has no client certificate {handle} to close");
        }
        r.reply_ok();
        Ok(())
    }
    fn finalize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!("(STUBBED) Finalize");
        self.shared_memory = None;
        r.reply_ok();
        Ok(())
    }

    /// A command of the emulator, not of the console: lengths of a pattern for hosts and of what takes its place.
    fn register_url_replacement(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const fn refused(why: ErrorDescription, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
            ResultCode::new(why as u32, ErrorModule::HTTP, summary, level)
        }
        let mut args = r.args();
        let [pattern_len, replacement_len] = args.raw::<[u32; 2]>()?;
        let pattern = part(args.static_buffer()?, pattern_len);
        let replacement = part(args.static_buffer()?, replacement_len);
        if put_off(m, r) {
            return Ok(());
        }
        if self.rules.has(&m.dirs, &pattern) {
            return Err(refused(ErrorDescription::AlreadyExists, ErrorSummary::InvalidArgument, ErrorLevel::Status));
        }
        if !self.rules.add(&m.dirs, &pattern, &replacement) {
            return Err(refused(
                ErrorDescription::InvalidCombination,
                ErrorSummary::InvalidArgument,
                ErrorLevel::Status,
            ));
        }
        if !self.rules.save(&m.dirs) {
            return Err(refused(ErrorDescription::OutOfMemory, ErrorSummary::Internal, ErrorLevel::Permanent));
        }
        r.reply_ok();
        Ok(())
    }
    /// Length of a pattern that was registered.
    fn unregister_url_replacement(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let len = args.raw()?;
        let pattern = part(args.static_buffer()?, len);
        if put_off(m, r) {
            return Ok(());
        }
        if !self.rules.delete(&m.dirs, &pattern) {
            let why = ErrorDescription::NotFound as u32;
            return Err(ResultCode::new(why, ErrorModule::HTTP, ErrorSummary::NotFound, ErrorLevel::Info));
        }
        self.rules.save(&m.dirs);
        r.reply_ok();
        Ok(())
    }
}
