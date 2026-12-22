// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! Files of the user's console: SecureInfo, friend code seed, OTP, movable.sed, and files that are
//! encrypted for it.

use crate::aes_keys::{self, Keys};
use crate::ecc;
use crate::rsa::RsaSlot;
use crate::system_save;
use crate::title::{Certificate, Otp};
use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use cal3ds_common::files::{FileLayer, RandomRead, UserDirs, UserPath};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniqueFile {
    SecureInfo,
    LocalFriendCodeSeed,
    Otp,
    Movable,
}
impl UniqueFile {
    pub const ALL: [Self; 4] = [Self::SecureInfo, Self::LocalFriendCodeSeed, Self::Otp, Self::Movable];
}
/// Values as the settings screen shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum UniqueStatus {
    Loaded = 0,
    InvalidSignature = 1,
    RegionChanged = 2,
    CannotValidateSignature = 3,
    #[default]
    NotFound = -1,
    Invalid = -2,
    IoError = -3,
    NoCryptoKeys = -4,
}

/// A wrong signature does not keep a file from being used; [`status`](Self::status) tells it to the user.
#[derive(Clone, Debug, Default)]
pub struct UniqueData {
    pub region: Option<u8>,
    pub serial: [u8; 0xF],
    pub secure_info: Vec<u8>,
    /// Never 0.
    pub friend_code_seed: Option<u64>,
    pub friend_code_seed_raw: Vec<u8>,
    pub otp: Option<Otp>,
    pub console_certificate: Option<Certificate>,
    /// The friend code seed, then the eight bytes that are only in movable.sed.
    pub movable_key_y: Option<[u8; 16]>,
    /// As in the file: 0x120 or 0x140 bytes.
    pub movable_raw: Vec<u8>,
    /// What loading found, in the order of [`UniqueFile`].
    pub statuses: [UniqueStatus; 4],
}

const SIGNATURE_SIZE: usize = 0x100;
const SECURE_INFO_SIZE: usize = 0x111;
const FRIEND_CODE_SEED_SIZE: usize = 0x110;
const MOVABLE_SIZE: usize = 0x120;
/// Has 16 bytes more and an AES MAC, which is not checked here nor in the C++.
const MOVABLE_FULL_SIZE: usize = 0x140;
/// In movable.sed, of the whole LocalFriendCodeSeed_B.
const MOVABLE_SEED_OFFSET: usize = 8;
const OTP_SIZE: usize = 0x100;
const REGIONS: u8 = 7;

impl UniqueData {
    /// Reads the key file if nobody did, and sets the console for [`open_unique_crypto`] and its neighbours.
    pub fn load(dirs: &UserDirs) -> Self {
        aes_keys::init_keys(dirs);
        let mut data = Self::default();
        for which in UniqueFile::ALL {
            data.load_file(aes_keys::keys(), which, &path(dirs, which));
        }
        *CONSOLE.write() = data.crypto();
        data
    }
    /// Looks again at a file that was not there or not usable, so that one just installed shows. Its data comes with the
    /// next [`load`](Self::load).
    pub fn status(&self, dirs: &UserDirs, which: UniqueFile) -> UniqueStatus {
        if self.has(which) {
            return self.statuses[which as usize];
        }
        aes_keys::init_keys(dirs);
        let mut fresh = Self::default();
        fresh.load_file(aes_keys::keys(), which, &path(dirs, which));
        fresh.statuses[which as usize]
    }
    pub fn is_linked(&self) -> bool {
        self.has(UniqueFile::Otp) && self.has(UniqueFile::SecureInfo) && self.has(UniqueFile::LocalFriendCodeSeed)
    }
    /// For files that only this console can read.
    pub fn crypto(&self) -> Option<UniqueCrypto> {
        Some(UniqueCrypto::new(&self.console_certificate.as_ref()?.public_key, self.otp?.device_id))
    }

    fn has(&self, which: UniqueFile) -> bool {
        match which {
            UniqueFile::SecureInfo => self.region.is_some(),
            UniqueFile::LocalFriendCodeSeed => self.friend_code_seed.is_some(),
            UniqueFile::Otp => self.otp.is_some(),
            UniqueFile::Movable => self.movable_key_y.is_some(),
        }
    }
    fn load_file(&mut self, keys: &Keys, which: UniqueFile, path: &Path) {
        let result = match which {
            UniqueFile::SecureInfo => self.load_secure_info(keys, path),
            UniqueFile::LocalFriendCodeSeed => self.load_friend_code_seed(keys, path),
            UniqueFile::Otp => self.load_otp(keys, path),
            UniqueFile::Movable => self.load_movable(keys, path),
        };
        self.statuses[which as usize] = result.unwrap_or_else(|status| status);
    }

    fn load_secure_info(&mut self, keys: &Keys, path: &Path) -> Result<UniqueStatus, UniqueStatus> {
        let raw = read(path, &[SECURE_INFO_SIZE])?;
        let (signature, body) = raw.split_at(SIGNATURE_SIZE);
        let serial = *body.last_chunk().expect("the size was checked");
        if serial != [0; 0xF] {
            self.region = Some(body[0]);
            self.serial = serial;
            self.secure_info = raw.clone();
        }

        let key = keys.rsa(RsaSlot::SecureInfo).ok_or(UniqueStatus::CannotValidateSignature)?;
        if key.verify(body, signature) {
            return Ok(UniqueStatus::Loaded);
        }
        let mut original = body.to_vec();
        for region in (0..REGIONS).filter(|region| *region != body[0]) {
            original[0] = region;
            if key.verify(&original, signature) {
                log::warn!("SecureInfo_A is region changed and its signature invalid");
                return Ok(UniqueStatus::RegionChanged);
            }
        }
        log::warn!("SecureInfo_A signature check failed");
        Ok(UniqueStatus::InvalidSignature)
    }
    fn load_friend_code_seed(&mut self, keys: &Keys, path: &Path) -> Result<UniqueStatus, UniqueStatus> {
        let raw = read(path, &[FRIEND_CODE_SEED_SIZE])?;
        let seed = u64::from_le_bytes(*raw.last_chunk().expect("the size was checked"));
        let status = friend_code_seed_status(keys, &raw, "LocalFriendCodeSeed_B");
        if seed != 0 {
            self.friend_code_seed = Some(seed);
            self.friend_code_seed_raw = raw;
        }
        Ok(status)
    }
    fn load_movable(&mut self, keys: &Keys, path: &Path) -> Result<UniqueStatus, UniqueStatus> {
        let raw = read(path, &[MOVABLE_SIZE, MOVABLE_FULL_SIZE])?;
        let status = friend_code_seed_status(keys, &raw[MOVABLE_SEED_OFFSET..][..FRIEND_CODE_SEED_SIZE], "movable.sed");
        if raw.starts_with(b"SEED") {
            self.movable_key_y = raw[..MOVABLE_SIZE].last_chunk().copied();
            self.movable_raw = raw;
        }
        Ok(status)
    }
    fn load_otp(&mut self, keys: &Keys, path: &Path) -> Result<UniqueStatus, UniqueStatus> {
        let (key, iv) = keys.otp().ok_or(UniqueStatus::NoCryptoKeys)?;
        let raw = read(path, &[OTP_SIZE])
            .map_err(|status| if status == UniqueStatus::IoError { UniqueStatus::NotFound } else { status })?;
        let otp = Otp::parse(&raw, &key, &iv).map_err(|_| UniqueStatus::Invalid)?;

        let issuer =
            if otp.is_dev() { "Nintendo CA - G3_NintendoCTR2dev" } else { "Nintendo CA - G3_NintendoCTR2prod" };
        let name = format!("CT{:08X}-{:02X}", otp.device_id, otp.system_type);
        let signature = ecc::Signature::from_bytes(&otp.certificate_signature);
        let certificate = Certificate::from_private_key(
            field(issuer),
            field(&name),
            otp.certificate_expiration,
            ecc::PrivateKey::new(&otp.certificate_private_key, true),
            signature,
        );
        let bytes = certificate.to_bytes();
        let signed = bytes.get(CERTIFICATE_BODY..).unwrap_or_default();
        if !keys.root_public_key().is_some_and(|root| root.verify(signed, &signature)) {
            log::error!("CTCert failed verification");
            return Err(UniqueStatus::IoError);
        }
        self.otp = Some(otp);
        self.console_certificate = Some(certificate);
        Ok(UniqueStatus::Loaded)
    }
}

/// Behind the type word and the ECDSA signature, which are padded to 0x40.
const CERTIFICATE_BODY: usize = 0x80;

/// A text field of a certificate.
fn field(text: &str) -> [u8; 0x40] {
    let mut out = [0; 0x40];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}
/// `raw` is a whole LocalFriendCodeSeed_B.
fn friend_code_seed_status(keys: &Keys, raw: &[u8], name: &str) -> UniqueStatus {
    let (signature, body) = raw.split_at(SIGNATURE_SIZE);
    match keys.rsa(RsaSlot::LocalFriendCodeSeed) {
        None => UniqueStatus::CannotValidateSignature,
        Some(key) if key.verify(body, signature) => UniqueStatus::Loaded,
        Some(_) => {
            log::warn!("{name} signature check failed");
            UniqueStatus::InvalidSignature
        }
    }
}
fn read(path: &Path, sizes: &[usize]) -> Result<Vec<u8>, UniqueStatus> {
    let info = fs::metadata(path).map_err(|_| UniqueStatus::NotFound)?;
    if !info.is_file() {
        return Err(UniqueStatus::IoError);
    }
    let fits = |len: u64| sizes.iter().any(|size| *size as u64 == len);
    if !fits(info.len()) {
        return Err(UniqueStatus::Invalid);
    }
    fs::read(path).ok().filter(|raw| fits(raw.len() as u64)).ok_or(UniqueStatus::IoError)
}

pub fn path(dirs: &UserDirs, which: UniqueFile) -> PathBuf {
    match which {
        UniqueFile::SecureInfo => dirs.get(UserPath::Nand).join("rw/sys/SecureInfo_A"),
        UniqueFile::LocalFriendCodeSeed => dirs.get(UserPath::Nand).join("rw/sys/LocalFriendCodeSeed_B"),
        UniqueFile::Otp => dirs.get(UserPath::SysData).join("otp.bin"),
        UniqueFile::Movable => dirs.get(UserPath::Nand).join("private/movable.sed"),
    }
}
/// Removes the console's files and the save data of `act`, `nim` and `frd`, which belong to it. As in the C++,
/// movable.sed stays. Goes on after an error and returns the first. A [`UniqueData`] that was loaded before is out of
/// date afterwards.
pub fn unlink_console(dirs: &UserDirs) -> io::Result<()> {
    const SAVES: [u32; 3] = [0x0001_002C, 0x0001_0032, 0x0001_0038];
    let saves = SAVES.map(|low| system_save::path(dirs, &system_save::binary_path(0, low)));
    let files =
        [UniqueFile::Otp, UniqueFile::SecureInfo, UniqueFile::LocalFriendCodeSeed].map(|which| path(dirs, which));
    *CONSOLE.write() = None;
    remove(&saves, &files)
}
fn remove(folders: &[PathBuf], files: &[PathBuf]) -> io::Result<()> {
    let mut first = Ok(());
    for result in folders.iter().map(fs::remove_dir_all).chain(files.iter().map(fs::remove_file)) {
        if let Err(error) = result
            && error.kind() != io::ErrorKind::NotFound
        {
            log::error!("Could not remove a file of the console: {error}");
            first = first.and(Err(error));
        }
    }
    first
}

/// Key and counter of files that are encrypted for one console. Titles whose contents came encrypted are stored
/// like this, so that the emulator does not make files that can be passed on.
///
/// The file starts with a header of 0x30 bytes: `AZCR`, version (u16, 0), size of the header (u16), eight bytes of
/// zeros, and the SHA-256 of key and counter. Files of older versions have none.
#[derive(Clone)]
pub struct UniqueCrypto {
    key: [u8; 16],
    counter: [u8; 16],
}
/// Of the console that [`UniqueData::load`] found last.
static CONSOLE: RwLock<Option<UniqueCrypto>> = RwLock::new(None);

const CRYPTO_MAGIC: &[u8; 4] = b"AZCR";
const CRYPTO_HEADER_SIZE: usize = 0x30;

impl UniqueCrypto {
    fn new(public_key: &[u8], device_id: u32) -> Self {
        /// `UniqueCryptoFileID::NCCH`, the only one.
        const PURPOSE: u32 = 0;
        let hash = Sha256::new()
            .chain_update(public_key)
            .chain_update(device_id.to_le_bytes())
            .chain_update(PURPOSE.to_le_bytes())
            .finalize();
        let mut counter = [0; 16];
        counter[..12].copy_from_slice(&hash[16..28]);
        Self { key: std::array::from_fn(|i| hash[i]), counter }
    }
    /// If the file has the header, for whichever console, or is an older one of this console.
    pub fn is_encrypted(&self, file: &dyn RandomRead) -> bool {
        let mut start = [0; 0x104];
        let len = file.read_at(0, &mut start).unwrap_or(0);
        header_size(&start[..len]).is_some() || self.is_old_file(start)
    }
    /// Fails if the file is for another console.
    pub fn open(&self, file: Arc<dyn RandomRead>) -> io::Result<Arc<dyn RandomRead>> {
        let mut start = [0; 0x104];
        let len = file.read_at(0, &mut start)?;
        let header_size = match header_size(&start[..len]) {
            Some(size) if start[0x10..CRYPTO_HEADER_SIZE] == self.fingerprint() => size,
            Some(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "the file is for another console")),
            None if len == start.len() && self.is_old_file(start) => 0,
            None => return Err(io::Error::new(io::ErrorKind::InvalidData, "not a file of this console")),
        };
        Ok(Arc::new(UniqueReader { file, crypto: self.clone(), header_size }))
    }
    pub fn create(&self, path: &Path) -> io::Result<UniqueWriter<File>> {
        UniqueWriter::new(File::create(path)?, self.clone())
    }

    fn fingerprint(&self) -> [u8; 0x20] {
        Sha256::new().chain_update(self.key).chain_update(self.counter).finalize().into()
    }
    fn apply(&self, offset: u64, data: &mut [u8]) {
        let mut cipher = ctr::Ctr128BE::<Aes128>::new(&self.key.into(), &self.counter.into());
        cipher.seek(offset);
        cipher.apply_keystream(data);
    }
    /// Without the header. "To be removed in a few years", so only what was stored like that.
    fn is_old_file(&self, mut start: [u8; 0x104]) -> bool {
        self.apply(0, &mut start);
        start.starts_with(b"Z3DS") || start.ends_with(b"NCCH") || start.ends_with(b"NCSD")
    }
}
/// `None` without a header.
fn header_size(start: &[u8]) -> Option<u64> {
    let valid = start.len() >= CRYPTO_HEADER_SIZE && start.starts_with(CRYPTO_MAGIC) && start[4..6] == [0, 0];
    valid.then(|| u64::from(u16::from_le_bytes([start[6], start[7]])))
}

struct UniqueReader {
    file: Arc<dyn RandomRead>,
    crypto: UniqueCrypto,
    header_size: u64,
}
impl RandomRead for UniqueReader {
    fn len(&self) -> u64 {
        self.file.len().saturating_sub(self.header_size)
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len() {
            return Ok(0);
        }
        let len = self.file.read_at(offset + self.header_size, out)?;
        self.crypto.apply(offset, &mut out[..len]);
        Ok(len)
    }
    fn layers(&self) -> Vec<FileLayer> {
        let mut layers = vec![FileLayer::Crypto];
        layers.extend(self.file.layers());
        layers
    }
}

/// Positions are those of the plain data. A compressed title goes back to its start to complete its header.
pub struct UniqueWriter<W> {
    file: W,
    crypto: UniqueCrypto,
    position: u64,
    buffer: Vec<u8>,
}
impl<W: Write + Seek> UniqueWriter<W> {
    fn new(mut file: W, crypto: UniqueCrypto) -> io::Result<Self> {
        let mut header = [0; CRYPTO_HEADER_SIZE];
        header[..4].copy_from_slice(CRYPTO_MAGIC);
        header[6] = CRYPTO_HEADER_SIZE as u8;
        header[0x10..].copy_from_slice(&crypto.fingerprint());
        file.write_all(&header)?;
        Ok(Self { file, crypto, position: 0, buffer: Vec::new() })
    }
}
impl<W: Write> Write for UniqueWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.clear();
        self.buffer.extend_from_slice(data);
        self.crypto.apply(self.position, &mut self.buffer);
        let len = self.file.write(&self.buffer)?;
        self.position += len as u64;
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl<W: Seek> Seek for UniqueWriter<W> {
    /// Not beyond the end, as in the C++.
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let header = CRYPTO_HEADER_SIZE as u64;
        let end = self.file.seek(SeekFrom::End(0))?.saturating_sub(header);
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => end.checked_add_signed(offset),
        };
        let target = target.filter(|target| *target <= end);
        self.file.seek(SeekFrom::Start(header + target.unwrap_or(self.position)))?;
        self.position = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// False without a console. [`UniqueData::load`] must have run.
pub fn is_unique_crypto(file: &dyn RandomRead) -> bool {
    CONSOLE.read().as_ref().is_some_and(|console| console.is_encrypted(file))
}
pub fn open_unique_crypto(file: Arc<dyn RandomRead>) -> io::Result<Arc<dyn RandomRead>> {
    console_crypto()?.open(file)
}
pub fn create_unique_crypto(path: &Path) -> io::Result<UniqueWriter<File>> {
    console_crypto()?.create(path)
}
/// Of the console that is linked.
pub fn console_crypto() -> io::Result<UniqueCrypto> {
    CONSOLE.read().clone().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no console is linked"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aes_keys::tests::hex;
    use crate::rsa::tests::test_key;

    /// A folder of this test alone.
    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-unique-{name}-{}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self, data: &[u8]) -> PathBuf {
            let path = self.0.join("file");
            fs::write(&path, data).unwrap();
            path
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Memory(Vec<u8>);
    impl RandomRead for Memory {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
            let rest = self.0.get(offset as usize..).unwrap_or_default();
            let len = rest.len().min(out.len());
            out[..len].copy_from_slice(&rest[..len]);
            Ok(len)
        }
    }

    /// The key of the tests signs for SecureInfo and the seed.
    fn keys() -> Keys {
        Keys::parse(&key_file())
    }
    fn key_file() -> String {
        let modulus = hex(&test_key().modulus);
        format!(
            ":RSA\nsecureInfoExp=11\nsecureInfoMod={modulus}\nlfcsExp=11\nlfcsMod={modulus}\n:AES\notpKey={0}\notpIV={0}",
            "11".repeat(16)
        )
    }
    /// The real signatures have 0x100 bytes; that of the test key is padded.
    fn signed(body: &[u8]) -> Vec<u8> {
        [&[0; 0x80], &test_key().sign(body).unwrap()[..], body].concat()
    }
    fn load(keys: &Keys, which: UniqueFile, path: &Path) -> (UniqueData, UniqueStatus) {
        let mut data = UniqueData::default();
        data.load_file(keys, which, path);
        let status = data.statuses[which as usize];
        (data, status)
    }

    #[test]
    fn secure_info() {
        let folder = Folder::new("secure-info");
        let body = |region: u8| [&[region, 0][..], b"XX0123456789012"].concat();
        let load = |raw: &[u8]| load(&keys(), UniqueFile::SecureInfo, &folder.file(raw));

        let raw = signed(&body(2));
        let (data, status) = load(&raw);
        assert_eq!((status, data.region, &data.serial), (UniqueStatus::Loaded, Some(2), b"XX0123456789012"));
        assert_eq!(data.secure_info, raw);
        assert!(!data.is_linked());

        let mut changed = raw.clone();
        changed[0x100] = 1;
        let (data, status) = load(&changed);
        assert_eq!((status, data.region), (UniqueStatus::RegionChanged, Some(1)));
        changed[0x110] ^= 1;
        let (data, status) = load(&changed);
        assert_eq!((status, data.region), (UniqueStatus::InvalidSignature, Some(1)));

        // Without a serial number the file counts as missing.
        let (data, status) = load(&signed(&[0; 0x11]));
        assert_eq!((status, data.region, data.secure_info.len()), (UniqueStatus::Loaded, None, 0));

        assert_eq!(load(&raw[1..]).1, UniqueStatus::Invalid);
        let path = folder.file(&raw);
        let (data, status) = super::tests::load(&Keys::default(), UniqueFile::SecureInfo, &path);
        assert_eq!((status, data.region), (UniqueStatus::CannotValidateSignature, Some(2)));
        assert_eq!(super::tests::load(&keys(), UniqueFile::SecureInfo, &folder.0).1, UniqueStatus::IoError);
        let missing = folder.0.join("missing");
        assert_eq!(super::tests::load(&keys(), UniqueFile::SecureInfo, &missing).1, UniqueStatus::NotFound);
    }

    #[test]
    fn friend_code_seed_and_movable() {
        let folder = Folder::new("seed");
        let load = |which, raw: &[u8]| load(&keys(), which, &folder.file(raw));
        let body = [0x0102_0304_0506_0708u64.to_le_bytes(), 0x1112_1314_1516_1718u64.to_le_bytes()].concat();
        let raw = signed(&body);
        let (data, status) = load(UniqueFile::LocalFriendCodeSeed, &raw);
        assert_eq!((status, data.friend_code_seed), (UniqueStatus::Loaded, Some(0x1112_1314_1516_1718)));
        assert_eq!(data.friend_code_seed_raw, raw);
        let (data, _) = load(UniqueFile::LocalFriendCodeSeed, &signed(&[0; 16]));
        assert_eq!(data.friend_code_seed, None);

        let mut movable = [b"SEED\0\x01\0\0", &raw[..], &[9; 8]].concat();
        let (data, status) = load(UniqueFile::Movable, &movable);
        assert_eq!(status, UniqueStatus::Loaded);
        assert_eq!(hex(&data.movable_key_y.unwrap()), "18171615141312110909090909090909");
        movable.resize(MOVABLE_FULL_SIZE, 7);
        let (data, status) = load(UniqueFile::Movable, &movable);
        assert_eq!((status, data.movable_raw.len()), (UniqueStatus::Loaded, MOVABLE_FULL_SIZE));
        movable[0x110] ^= 1;
        assert_eq!(load(UniqueFile::Movable, &movable).1, UniqueStatus::InvalidSignature);
        movable[0] = 0;
        assert_eq!(load(UniqueFile::Movable, &movable).0.movable_key_y, None);
        movable.pop();
        assert_eq!(load(UniqueFile::Movable, &movable).1, UniqueStatus::Invalid);
    }

    #[test]
    fn otp_needs_keys_before_a_file() {
        let folder = Folder::new("otp");
        let missing = folder.0.join("missing");
        assert_eq!(load(&Keys::default(), UniqueFile::Otp, &missing).1, UniqueStatus::NoCryptoKeys);
        assert_eq!(load(&keys(), UniqueFile::Otp, &missing).1, UniqueStatus::NotFound);
        assert_eq!(load(&keys(), UniqueFile::Otp, &folder.file(&[0; 0xFF])).1, UniqueStatus::Invalid);
    }

    #[test]
    fn unlinking_goes_on_after_what_is_missing() {
        let folder = Folder::new("unlink");
        let save = folder.0.join("save");
        fs::create_dir_all(save.join("a/b")).unwrap();
        fs::write(save.join("a/b/c"), b"x").unwrap();
        let file = folder.file(b"x");
        remove(&[folder.0.join("none"), save.clone()], &[folder.0.join("none"), file.clone()]).unwrap();
        assert!(!save.exists() && !file.exists());
        // A folder where a file should be is an error, and the rest is removed all the same.
        let file = folder.file(b"x");
        assert!(remove(&[], &[folder.0.clone(), file.clone()]).is_err());
        assert!(!file.exists());
    }

    fn crypto() -> UniqueCrypto {
        UniqueCrypto::new(&[0xAB; 60], 0x1234_5678)
    }

    #[test]
    fn encrypted_file() {
        let plain: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let mut writer = UniqueWriter::new(io::Cursor::new(Vec::new()), crypto()).unwrap();
        writer.write_all(b"later").unwrap();
        writer.write_all(&plain[5..333]).unwrap();
        writer.write_all(&plain[333..]).unwrap();
        writer.seek(SeekFrom::Start(0)).unwrap();
        writer.write_all(&plain[..5]).unwrap();
        assert!(writer.seek(SeekFrom::End(1)).is_err() && writer.seek(SeekFrom::Current(-6)).is_err());
        assert_eq!(writer.stream_position().unwrap(), 5);
        writer.write_all(&plain[5..6]).unwrap();
        assert_eq!(writer.seek(SeekFrom::End(0)).unwrap(), 1000);

        let raw = writer.file.into_inner();
        assert_eq!(hex(&raw[..0x10]), "415a4352000030000000000000000000");
        assert_eq!(raw.len(), 0x30 + 1000);
        let file = Arc::new(Memory(raw.clone()));
        assert!(crypto().is_encrypted(&*file));
        let opened = crypto().open(file.clone()).unwrap();
        assert_eq!(opened.len(), 1000);
        assert_eq!(opened.layers()[0], FileLayer::Crypto);
        for (offset, len) in [(0, 1000), (0, 16), (17, 30), (999, 1)] {
            let mut out = vec![0; len];
            opened.read_exact_at(offset as u64, &mut out).unwrap();
            assert_eq!(out, plain[offset..offset + len]);
        }
        let mut out = [0; 8];
        assert_eq!(opened.read_at(996, &mut out).unwrap(), 4);
        assert_eq!(out[..4], plain[996..]);
        assert_eq!((opened.read_at(1000, &mut out).unwrap(), opened.read_at(u64::MAX, &mut out).unwrap()), (0, 0));

        // Of another console: known as encrypted, but not opened.
        let other = UniqueCrypto::new(&[0xAB; 60], 1);
        assert!(other.is_encrypted(&*file) && other.open(file).is_err());
    }

    #[test]
    fn encrypted_file_without_header() {
        for (offset, magic) in [(0, b"Z3DS"), (0x100, b"NCCH"), (0x100, b"NCSD")] {
            let mut data = vec![0x33; 0x200];
            data[offset..offset + 4].copy_from_slice(magic);
            let plain = data.clone();
            assert!(!crypto().is_encrypted(&Memory(plain.clone())));
            crypto().apply(0, &mut data);
            let file = Arc::new(Memory(data));
            assert!(crypto().is_encrypted(&*file));
            let opened = crypto().open(file).unwrap();
            let mut out = vec![0; 0x200];
            opened.read_exact_at(0, &mut out).unwrap();
            assert_eq!(out, plain);
        }
        for len in [0, 0x2F, 0x103, 0x200] {
            assert!(crypto().open(Arc::new(Memory(vec![0; len]))).is_err());
        }
    }

    /// Against Python's hashlib and cryptography.
    #[test]
    fn keys_of_a_console() {
        let UniqueCrypto { key, counter } = crypto();
        assert_eq!(
            (hex(&key).as_str(), hex(&counter).as_str()),
            ("63d0f06409021aaab542a3f238ed4d92", "211e8f52e95fee2ee9ab6b9a00000000")
        );
        let mut stream = [0; 20];
        crypto().apply(0x1_0000_0004, &mut stream);
        assert_eq!(hex(&stream), "10eda0f859f603947063257f54dc7420c09d39de");
    }

    /// For the tests that need [`CONSOLE`] to be theirs.
    static CONSOLE_IN_USE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    /// A whole console with made-up keys: its files, the certificate from its OTP, a file encrypted for it, and unlinking.
    #[test]
    #[ignore = "needs fs-writable-archives"]
    fn whole_console() {
        let _in_use = CONSOLE_IN_USE.lock();
        let folder = Folder::new("console");
        let dirs = UserDirs::new(folder.0.clone());
        let write = |which, data: &[u8]| {
            let path = path(&dirs, which);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        };
        write(UniqueFile::SecureInfo, &signed(&[&[2, 0][..], b"XX0123456789012"].concat()));
        write(UniqueFile::LocalFriendCodeSeed, &signed(&[5; 16]));

        let root = ecc::PrivateKey::generate();
        // Above the order, as in some consoles.
        let private = [0xF1; 0x20];
        let public = ecc::PrivateKey::new(&private, true).public();
        let mut certificate = [0; 0x100];
        certificate[..0x40].copy_from_slice(&field("Nintendo CA - G3_NintendoCTR2prod"));
        certificate[0x43] = 2;
        certificate[0x44..0x84].copy_from_slice(&field("CT0000BEEF-00"));
        certificate[0x84..0x88].copy_from_slice(&0x6000_0000u32.to_be_bytes());
        certificate[0x88..0xC4].copy_from_slice(&public.to_bytes());

        let otp = |signature: ecc::Signature| {
            let mut otp = vec![0; OTP_SIZE - 0x20];
            otp[..4].copy_from_slice(&0xDEAD_B00Fu32.to_le_bytes());
            otp[4..8].copy_from_slice(&0xBEEFu32.to_le_bytes());
            otp[0x18] = 5;
            otp[0x20..0x24].copy_from_slice(&0x6000_0000u32.to_le_bytes());
            otp[0x24..0x44].copy_from_slice(&private);
            otp[0x44..0x80].copy_from_slice(&signature.to_bytes());
            let hash = Sha256::digest(&otp);
            otp.extend(hash);
            otp
        };
        let mut keys = keys();
        let load = |keys: &Keys| {
            let mut data = UniqueData::default();
            UniqueFile::ALL.into_iter().for_each(|which| data.load_file(keys, which, &path(&dirs, which)));
            data
        };
        write(UniqueFile::Otp, &otp(root.sign(&certificate)));
        let without_root = load(&keys);
        assert_eq!(without_root.statuses[UniqueFile::Otp as usize], UniqueStatus::IoError);
        assert!(!without_root.is_linked());

        // From here on as the emulator does it, with the keys in a file. That works although `keys` was used before.
        assert!(aes_keys::keys().rsa(RsaSlot::SecureInfo).is_none());
        keys.set_root_public_key(root.public());
        let text = format!("{}\n:ECC\nrootPublicXY={}\n", key_file(), hex(&root.public().to_bytes()));
        fs::write(dirs.get(UserPath::SysData).join(aes_keys::KEYS_FILE), text).unwrap();
        let data = UniqueData::load(&dirs);
        assert_eq!(
            data.statuses,
            [UniqueStatus::Loaded, UniqueStatus::Loaded, UniqueStatus::Loaded, UniqueStatus::NotFound]
        );
        assert!(data.is_linked());
        assert_eq!(data.console_certificate.as_ref().unwrap().public_key, public.to_bytes());

        let title = folder.0.join("title");
        create_unique_crypto(&title).unwrap().write_all(b"NCCH").unwrap();
        let file = Arc::new(Memory(fs::read(&title).unwrap()));
        assert!(is_unique_crypto(&*file));
        let mut out = [0; 4];
        open_unique_crypto(file).unwrap().read_exact_at(0, &mut out).unwrap();
        assert_eq!(&out, b"NCCH");

        let save = path(&dirs, UniqueFile::SecureInfo)
            .ancestors()
            .nth(3)
            .unwrap()
            .join("data/00000000000000000000000000000000/sysdata/0001002C/00000000");
        fs::create_dir_all(&save).unwrap();
        unlink_console(&dirs).unwrap();
        assert!(!save.exists());
        assert!(!load(&keys).is_linked() && console_crypto().is_err());
        assert_eq!(data.status(&dirs, UniqueFile::Movable), UniqueStatus::NotFound);

        write(UniqueFile::Otp, &otp(root.sign(b"something else")));
        assert_eq!(load(&keys).statuses[UniqueFile::Otp as usize], UniqueStatus::IoError);
    }

    #[test]
    fn nothing_opens_without_a_console() {
        let _in_use = CONSOLE_IN_USE.lock();
        assert!(!is_unique_crypto(&Memory(vec![0; 0x200])));
        assert!(open_unique_crypto(Arc::new(Memory(vec![0; 0x200]))).is_err());
        assert!(create_unique_crypto(Path::new("never made")).is_err());
        assert!(!Path::new("never made").exists());
    }
}
