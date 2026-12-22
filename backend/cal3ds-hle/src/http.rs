// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-http`: http:C client service with client certificates and URL replacement.
//!
//! `http:C`. Requests run with `ureq` through `Request::run_async`.
//! Build agents from `cal3ds_net::http_config`.
//! The client certificate and the encrypted defaults come from the console files of the user; none are in this repository.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Http {
    _private: (),
}
impl Module for Http {
    const NAME: &'static str = "HTTP";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "http:C", kind: PortKind::Service, max_sessions: 32, commands: HTTP_C }];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-http")
    }
}
impl State for Http {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-http")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-http")
    }
}
impl Http {
    /// Client certificate A and its key, for `ssl:C`.
    pub fn client_certificate(&self) -> Option<(&[u8], &[u8])> {
        todo!("svc-b-http")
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
    Command { id: 0x000A, name: "BeginRequestAsync", run: Some(Http::begin_request_async) },
    Command { id: 0x000B, name: "ReceiveData", run: Some(Http::receive_data) },
    Command { id: 0x000C, name: "ReceiveDataTimeout", run: Some(Http::receive_data_timeout) },
    Command { id: 0x000D, name: "SetProxy", run: None },
    Command { id: 0x000E, name: "SetProxyDefault", run: Some(Http::set_proxy_default) },
    Command { id: 0x000F, name: "SetBasicAuthorization", run: None },
    Command { id: 0x0010, name: "SetSocketBufferSize", run: None },
    Command { id: 0x0011, name: "AddRequestHeader", run: Some(Http::add_request_header) },
    Command { id: 0x0012, name: "AddPostDataAscii", run: Some(Http::add_post_data_ascii) },
    Command { id: 0x0013, name: "AddPostDataBinary", run: Some(Http::add_post_data_binary) },
    Command { id: 0x0014, name: "AddPostDataRaw", run: Some(Http::add_post_data_raw) },
    Command { id: 0x0015, name: "SetPostDataType", run: Some(Http::set_post_data_type) },
    Command { id: 0x0016, name: "SendPostDataAscii", run: Some(Http::send_post_data_ascii) },
    Command { id: 0x0017, name: "SendPostDataAsciiTimeout", run: Some(Http::send_post_data_ascii_timeout) },
    Command { id: 0x0018, name: "SendPostDataBinary", run: Some(Http::send_post_data_binary) },
    Command { id: 0x0019, name: "SendPostDataBinaryTimeout", run: Some(Http::send_post_data_binary_timeout) },
    Command { id: 0x001A, name: "SendPostDataRaw", run: Some(Http::send_post_data_raw) },
    Command { id: 0x001B, name: "SendPostDataRawTimeout", run: Some(Http::send_post_data_raw_timeout) },
    Command { id: 0x001C, name: "SetPostDataEncoding", run: Some(Http::set_post_data_encoding) },
    Command { id: 0x001D, name: "NotifyFinishSendPostData", run: Some(Http::notify_finish_send_post_data) },
    Command { id: 0x001E, name: "GetResponseHeader", run: Some(Http::get_response_header) },
    Command { id: 0x001F, name: "GetResponseHeaderTimeout", run: Some(Http::get_response_header_timeout) },
    Command { id: 0x0020, name: "GetResponseData", run: Some(Http::get_response_data) },
    Command { id: 0x0021, name: "GetResponseDataTimeout", run: Some(Http::get_response_data_timeout) },
    Command { id: 0x0022, name: "GetResponseStatusCode", run: Some(Http::get_response_status_code) },
    Command { id: 0x0023, name: "GetResponseStatusCodeTimeout", run: Some(Http::get_response_status_code_timeout) },
    Command { id: 0x0024, name: "AddTrustedRootCA", run: Some(Http::add_trusted_root_ca) },
    Command { id: 0x0025, name: "AddDefaultCert", run: Some(Http::add_default_cert) },
    Command { id: 0x0026, name: "SelectRootCertChain", run: None },
    Command { id: 0x0027, name: "SetClientCert", run: None },
    Command { id: 0x0028, name: "SetDefaultClientCert", run: Some(Http::set_default_client_cert) },
    Command { id: 0x0029, name: "SetClientCertContext", run: Some(Http::set_client_cert_context) },
    Command { id: 0x002A, name: "GetSSLError", run: Some(Http::get_ssl_error) },
    Command { id: 0x002B, name: "SetSSLOpt", run: Some(Http::set_ssl_opt) },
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
    Command { id: 0x0037, name: "SetKeepAlive", run: Some(Http::set_keep_alive) },
    Command { id: 0x0038, name: "SetPostDataTypeSize", run: Some(Http::set_post_data_type_size) },
    Command { id: 0x0039, name: "Finalize", run: Some(Http::finalize) },
    Command { id: 0x0C00, name: "RegisterURLReplacement", run: Some(Http::register_url_replacement) },
    Command { id: 0x0C01, name: "UnregisterURLReplacement", run: Some(Http::unregister_url_replacement) },
];

// Handlers of the tables above.
impl Http {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn create_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn close_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn cancel_connection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_request_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_download_size_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn initialize_connection_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn begin_request(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn begin_request_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn receive_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn receive_data_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_proxy_default(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_request_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_post_data_ascii(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_post_data_binary(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_post_data_raw(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_post_data_type(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_ascii(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_ascii_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_binary(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_binary_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_raw(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn send_post_data_raw_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_post_data_encoding(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn notify_finish_send_post_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_header_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_data_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_status_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_response_status_code_timeout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_trusted_root_ca(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn add_default_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_default_client_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_client_cert_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn get_ssl_error(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_ssl_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn open_client_cert_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn open_default_client_cert_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn close_client_cert_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_keep_alive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn set_post_data_type_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn register_url_replacement(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
    fn unregister_url_replacement(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-http")
    }
}
