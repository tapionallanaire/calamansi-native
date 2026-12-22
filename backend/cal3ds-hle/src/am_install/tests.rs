// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/tests/core/file_sys/cia_install.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! All keys and certificates here are made up.

use super::ncch_writer::{NcchWriter, WriteError};
use super::trust::{self, Trust};
use super::*;
use aes::Aes128;
use aes::cipher::{BlockEncrypt, BlockEncryptMut, KeyInit, KeyIvInit, block_padding::NoPadding};
use cal3ds_api::ResultCode;
use cal3ds_common::container::{Z3dsMetadata, compress_z3ds, create_tar};
use cal3ds_common::files::{HostFile, OpenMode};
use cal3ds_fs::aes_keys::{Keys, slot};
use cal3ds_fs::archive::ArchiveFile;
use cal3ds_fs::ncch::NcchHeader;
use cal3ds_fs::rsa::RsaKey;
use cal3ds_fs::title::{Certificate, Content, public_key_type, signature_type};
use cal3ds_fs::{errors, seed};
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const GAME: u64 = 0x0004_0000_0F70_0A00;
const DLC: u64 = 0x0004_008C_0F70_0A00;
const TICKET: u64 = 0x0011_2233_4455_6677;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cal3ds-am-install-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.join("user"))
    }
    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31) as u8 ^ (i >> 8) as u8).wrapping_add(seed)).collect()
}
fn put(out: &mut [u8], at: usize, data: &[u8]) {
    out[at..at + data.len()].copy_from_slice(data);
}
fn hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

// NCCH

const NO_CRYPTO: u8 = 4;
/// Extended header, ExeFS with icon, code and a file of another size, a gap, and RomFS. Not encrypted.
fn ncch(title_id: u64, version: u16, seed: u8) -> Vec<u8> {
    let mut header: NcchHeader = bytemuck::Zeroable::zeroed();
    header.signature = *pattern(seed ^ 0x55, 0x100).first_chunk().unwrap();
    header.magic = *b"NCCH";
    header.version = version;
    header.partition_id = (title_id ^ 0x0123_4567_0000_0000).to_le_bytes();
    header.program_id = title_id.to_le_bytes();
    header.exheader_size = 0x400;
    header.flags = [0, 0, 0, 0, 1, 3, 0, NO_CRYPTO];
    (header.exefs_offset, header.exefs_size) = (6, 8);
    (header.romfs_offset, header.romfs_size) = (15, 9);
    header.content_size = 25;

    let mut out = vec![0; 25 * 0x200];
    let mut exheader = pattern(seed, 0x800);
    exheader[..0x400].fill(0);
    put(&mut exheader, 0x200, &title_id.to_le_bytes());
    put(&mut out, 0x200, &exheader);
    for (i, (name, offset, size)) in
        [(&b"icon"[..], 0u32, 0x300u32), (b".code", 0x400, 0x3F0), (b"banner", 0x800, 0x200), (b"logo", 0xA00, 0x201)]
            .into_iter()
            .enumerate()
    {
        put(&mut out, 0xC00 + 0x10 * i, name);
        put(&mut out, 0xC08 + 0x10 * i, &offset.to_le_bytes());
        put(&mut out, 0xC0C + 0x10 * i, &size.to_le_bytes());
        put(&mut out, 0xE00 + offset as usize, &pattern(seed ^ i as u8, size as usize));
    }
    put(&mut out, 15 * 0x200, &pattern(seed ^ 0x77, 9 * 0x200));
    // Between ExeFS and RomFS, and behind both.
    put(&mut out, 14 * 0x200, &pattern(9, 0x200));
    put(&mut out, 24 * 0x200, &pattern(8, 0x200));
    put(&mut out, 0, bytemuck::bytes_of(&header));
    out
}
/// Block by block, with a counter that is a number.
fn ctr(key: &[u8; 16], counter: u128, first_block: u128, data: &mut [u8]) {
    let cipher = Aes128::new(key.into());
    for (i, block) in data.chunks_mut(16).enumerate() {
        let mut pad = (counter + first_block + i as u128).to_be_bytes().into();
        cipher.encrypt_block(&mut pad);
        block.iter_mut().zip(pad).for_each(|(byte, pad)| *byte ^= pad);
    }
}
/// What [`ncch`] makes, as the shop has it.
fn encrypt(plain: &[u8], keys: &Keys, flag3: u8, flag7: u8, seed: Option<[u8; 16]>) -> Vec<u8> {
    let mut out = plain.to_vec();
    out[0x18B] = flag3;
    out[0x18F] = flag7;
    let y: [u8; 16] = *out.first_chunk().unwrap();
    let second_y = match seed {
        Some(seed) => *Sha256::digest([y, seed].concat()).first_chunk().unwrap(),
        None => y,
    };
    let second_slot = match flag3 {
        0 => slot::NCCH_SECURE1,
        1 => slot::NCCH_SECURE2,
        10 => slot::NCCH_SECURE3,
        _ => slot::NCCH_SECURE4,
    };
    let (first, second) = match flag7 & 1 {
        0 => (keys.with_y(slot::NCCH_SECURE1, &y).unwrap(), keys.with_y(second_slot, &second_y).unwrap()),
        _ => ([0; 16], [0; 16]),
    };
    let partition = u64::from_le_bytes(plain[0x108..0x110].try_into().unwrap());
    let version = plain[0x112];
    let counter = |section: u128, offset: usize| match version {
        1 => u128::from(partition.swap_bytes()) << 64 | offset as u128,
        _ => u128::from(partition) << 64 | section << 56,
    };
    let mut region = |key, section, base: usize, at: usize, size: usize| {
        ctr(key, counter(section, base), ((at - base) / 16) as u128, &mut out[at..at + size]);
    };
    region(&first, 1, 0x200, 0x200, 0x800);
    region(&first, 2, 0xC00, 0xC00, 0x200);
    region(&first, 2, 0xC00, 0xE00, 0x400);
    region(&second, 2, 0xC00, 0x1200, 0x400);
    region(&first, 2, 0xC00, 0x1600, 0x200);
    region(&second, 2, 0xC00, 0x1800, 0x400);
    region(&second, 3, 0x1E00, 0x1E00, 0x1200);
    out
}
fn write_ncch(folder: &Folder, keys: &Keys, data: &[u8], step: usize) -> Result<Vec<u8>, WriteError> {
    let path = folder.0.join("out.app");
    let file = HostFile::open(&path, OpenMode::Write).unwrap();
    let mut writer = NcchWriter::new(Box::new(file), true, false).unwrap();
    for part in data.chunks(step) {
        writer.write(keys, &folder.dirs(), part)?;
    }
    writer.finish()?;
    Ok(std::fs::read(path).unwrap())
}

#[test]
fn ncch_is_decrypted_on_the_way() {
    let folder = Folder::new();
    let keys = keys();
    assert!(seed::add(&folder.dirs(), GAME, [0x5A; 16]));
    for version in [0, 1, 2] {
        let plain = ncch(GAME, version, 3);
        for (flag3, flag7, seed) in [
            (0, 0, None),
            (1, 0, None),
            (10, 0, None),
            (11, 0x20, Some([0x5A; 16])),
            (0, 0x20, Some([0x5A; 16])),
            (0, 1, None),
        ] {
            let encrypted = encrypt(&plain, keys, flag3, flag7, seed);
            assert_ne!(encrypted[0x200..], plain[0x200..]);
            let mut expected = plain.clone();
            (expected[0x18B], expected[0x18F]) = (flag3, flag7 | NO_CRYPTO);
            for step in [usize::MAX, 0x200, 7, 0x1001] {
                let result = write_ncch(&folder, keys, &encrypted, step).unwrap();
                assert!(result == expected, "version {version}, flags {flag3} {flag7}, step {step:#x}");
            }
        }
    }
    // Not encrypted, or no NCCH.
    let plain = ncch(GAME, 0, 3);
    assert!(write_ncch(&folder, keys, &plain, 0x333).unwrap() == plain);
    let other = pattern(0, 0x1234);
    assert!(write_ncch(&folder, keys, &other, 0x333).unwrap() == other);
}

#[test]
fn ncch_that_cannot_be_decrypted() {
    let folder = Folder::new();
    let plain = ncch(GAME, 0, 3);
    let write = |keys: &Keys, data: &[u8]| write_ncch(&folder, keys, data, 0x400).err();
    assert_eq!(write(keys(), &encrypt(&plain, keys(), 2, 0, None)), Some(WriteError::Failed), "key slot");
    assert_eq!(write(keys(), &encrypt(&plain, keys(), 0, 0x20, Some([1; 16]))), Some(WriteError::Failed), "seed");
    assert_eq!(write(&Keys::parse(""), &encrypt(&plain, keys(), 0, 0, None)), Some(WriteError::Failed), "keys");
    let version = ncch(GAME, 3, 3);
    assert_eq!(write(keys(), &encrypt(&version, keys(), 0, 0, None)), Some(WriteError::Failed), "version");

    // `NCCHCryptoFile flags IsEncryptedError when blocking unauthorized encrypted NCCH`
    let path = folder.0.join("blocked.app");
    let file = HostFile::open(&path, OpenMode::Write).unwrap();
    let mut writer = NcchWriter::new(Box::new(file), false, false).unwrap();
    let header = encrypt(&plain, keys(), 0, 0, None);
    let mut write = |data: &[u8]| writer.write(keys(), &folder.dirs(), data);
    assert_eq!(write(&header[..0x1FF]), Ok(()));
    assert_eq!(write(&header[0x1FF..0x200]), Err(WriteError::Encrypted));
    assert_eq!(write(&[0]), Err(WriteError::Encrypted));
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
}

// RSA

/// A key from many small primes: made in no time, worth nothing, but an RSA key like any other.
fn rsa(bits: usize, seed: u64) -> RsaKey {
    fn is_prime(n: u64) -> bool {
        let power = |mut base: u128, mut exponent: u64| {
            let mut out = 1;
            while exponent != 0 {
                if exponent & 1 != 0 {
                    out = out * base % u128::from(n);
                }
                base = base * base % u128::from(n);
                exponent >>= 1;
            }
            out as u64
        };
        let shift = (n - 1).trailing_zeros();
        [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37].iter().all(|base| {
            let first = power(*base, (n - 1) >> shift);
            first == 1 || (0..shift).any(|i| power(*base, (n - 1) >> shift << i) == n - 1)
        })
    }
    const EXPONENT: u64 = 0x10001;
    let start = u64::MAX - (seed << 24);
    let primes = (0..).map(|i| start - 2 * i).filter(|n| (n - 1) % EXPONENT != 0 && is_prime(*n)).take(bits / 64);
    let (modulus, phi) = primes
        .fold((BigUint::from(1u8), BigUint::from(1u8)), |(modulus, phi), prime| (modulus * prime, phi * (prime - 1)));
    let private = (1..EXPONENT).map(|k| &phi * k + 1u8).find(|n| n % EXPONENT == BigUint::ZERO).unwrap() / EXPONENT;
    RsaKey { modulus: modulus.to_bytes_be(), exponent: vec![1, 0, 1], private: Some(private.to_bytes_be()) }
}

struct Signers {
    root: RsaKey,
    ca: RsaKey,
    tickets: RsaKey,
    metadata: RsaKey,
    descriptor: RsaKey,
    data: RsaKey,
    program: RsaKey,
}
fn signers() -> &'static Signers {
    static SIGNERS: OnceLock<Signers> = OnceLock::new();
    SIGNERS.get_or_init(|| Signers {
        root: rsa(4096, 1),
        ca: rsa(2048, 2),
        tickets: rsa(2048, 3),
        metadata: rsa(2048, 4),
        descriptor: rsa(2048, 5),
        data: rsa(2048, 6),
        program: rsa(2048, 7),
    })
}
/// A key file with all that is needed here.
fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut text =
            format!(":AES\ngeneratorConstant={}\ncommon0={}\n", hex(&pattern(77, 16)), hex(&pattern(78, 16)));
        for slot in [0x2C, 0x25, 0x18, 0x1B, 0x3D] {
            text += &format!("slot0x{slot:02X}KeyX={}\n", hex(&pattern(slot, 16)));
        }
        text += ":RSA\n";
        let signers = signers();
        for (name, key) in [("esRoot", &signers.root), ("accessDesc", &signers.descriptor), ("ncchCfa", &signers.data)]
        {
            text += &format!("{name}Exp=010001\n{name}Mod={}\n", hex(&key.modulus));
        }
        Keys::parse(&text)
    })
}

fn text<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0; N];
    put(&mut out, 0, text.as_bytes());
    out
}
fn certificate(issuer: &str, name: &str, key: &RsaKey, signer: &RsaKey) -> Vec<u8> {
    let is_long = |key: &RsaKey| key.modulus.len() == 0x200;
    let kind = if is_long(signer) { signature_type::RSA_4096_SHA256 } else { signature_type::RSA_2048_SHA256 };
    let mut body = text::<0x40>(issuer).to_vec();
    let key_type = if is_long(key) { public_key_type::RSA_4096 } else { public_key_type::RSA_2048 };
    body.extend(key_type.to_be_bytes());
    body.extend(text::<0x40>(name));
    body.extend([0; 4]);
    body.extend_from_slice(&key.modulus);
    body.extend([0, 1, 0, 1]);
    body.resize(body.len().next_multiple_of(0x40), 0);
    [with_signature(kind, &signer.sign(&body).unwrap()), body].concat()
}
fn with_signature(kind: u32, signature: &[u8]) -> Vec<u8> {
    let mut out = [&kind.to_be_bytes(), signature].concat();
    out.resize(out.len().next_multiple_of(0x40), 0);
    out
}
const CA: &str = "Root-CA00000001";
fn chain() -> [Vec<u8>; 3] {
    let Signers { root, ca, tickets, metadata, .. } = signers();
    [
        certificate("Root", "CA00000001", ca, root),
        certificate(CA, "XS00000001", tickets, ca),
        certificate(CA, "CP00000001", metadata, ca),
    ]
}

// CIA

fn ticket_bytes(title_id: u64, title_key: [u8; 16], console_id: u32) -> Vec<u8> {
    let mut body = [0; 0x164 + 0x28];
    put(&mut body, 0, format!("{CA}-XS00000001").as_bytes());
    body[0x7C] = 1;
    let common = keys().common(0).unwrap();
    let mut iv = [0; 16];
    put(&mut iv, 0, &title_id.to_be_bytes());
    let mut key = title_key;
    cbc::Encryptor::<Aes128>::new(&common.into(), &iv.into()).encrypt_padded_mut::<NoPadding>(&mut key, 16).unwrap();
    put(&mut body, 0x7F, &key);
    put(&mut body, 0x90, &TICKET.to_be_bytes());
    put(&mut body, 0x98, &console_id.to_be_bytes());
    put(&mut body, 0x9C, &title_id.to_be_bytes());
    put(&mut body, 0x164 + 4, &0x28u32.to_be_bytes());
    let signature = signers().tickets.sign(&body).unwrap();
    [with_signature(signature_type::RSA_2048_SHA256, &signature), body.to_vec()].concat()
}

#[derive(Clone)]
struct Part {
    id: u32,
    kind: u16,
    data: Vec<u8>,
    present: bool,
}
fn part(id: u32, data: Vec<u8>) -> Part {
    Part { id, kind: 0, data, present: true }
}
fn tmd_bytes(title_id: u64, version: u16, parts: &[Part]) -> Vec<u8> {
    let content = |(i, part): (usize, &Part)| Content {
        id: part.id,
        index: i as u16,
        kind: part.kind,
        size: part.data.len() as u64,
        hash: Sha256::digest(&part.data).into(),
    };
    let empty = [with_signature(signature_type::RSA_2048_SHA256, &[0; 0x100]), vec![0; 0x9C4]].concat();
    let mut tmd = TitleMetadata::parse(&empty).unwrap();
    tmd.issuer = format!("{CA}-CP00000001");
    tmd.format_version = 1;
    (tmd.title_id, tmd.title_version, tmd.title_type) = (title_id, version, 0x40);
    tmd.contents = parts.iter().enumerate().map(content).collect();
    // Saving makes the hashes, which are signed.
    let mut tmd = TitleMetadata::parse(&tmd.to_bytes()).unwrap();
    tmd.signature = signers().metadata.sign(tmd.signed_data()).unwrap();
    tmd.to_bytes()
}
const TITLE_KEY: [u8; 16] = *b"key of the title";
fn cia(title_id: u64, version: u16, parts: &[Part]) -> Vec<u8> {
    cia_of(&chain().concat(), &ticket_bytes(title_id, TITLE_KEY, 0), &tmd_bytes(title_id, version, parts), parts)
}
/// Encrypts with the title key what the metadata says is encrypted.
fn cia_of(chain: &[u8], ticket: &[u8], tmd: &[u8], parts: &[Part]) -> Vec<u8> {
    let mut header = vec![0; 0x2020];
    let mut contents = Vec::new();
    for (i, part) in parts.iter().enumerate().filter(|(_, part)| part.present) {
        header[0x20 + i / 8] |= 0x80 >> (i % 8);
        contents.extend(encrypt_content(i, part));
    }
    let sizes = [(0, 0x2020), (8, chain.len()), (0xC, ticket.len()), (0x10, tmd.len()), (0x18, contents.len())];
    sizes.iter().for_each(|(at, size)| put(&mut header, *at, &(*size as u32).to_le_bytes()));
    let mut out = Vec::new();
    for section in [&header[..], chain, ticket, tmd, &contents] {
        out.resize(out.len().next_multiple_of(0x40), 0);
        out.extend_from_slice(section);
    }
    out
}
fn encrypt_content(index: usize, part: &Part) -> Vec<u8> {
    let mut data = part.data.clone();
    if part.kind & Content::ENCRYPTED != 0 {
        let mut iv = [0; 16];
        put(&mut iv, 0, &(index as u16).to_be_bytes());
        let len = data.len();
        let cipher = cbc::Encryptor::<Aes128>::new(&TITLE_KEY.into(), &iv.into());
        cipher.encrypt_padded_mut::<NoPadding>(&mut data, len).unwrap();
    }
    data
}

fn install(dirs: &UserDirs, path: &Path) -> InstallStatus {
    install_cia(dirs, path, &mut |_, _| true)
}
/// Names of the files in the content folder.
fn installed_files(dirs: &UserDirs, title_id: u64) -> Vec<String> {
    let folder = title_paths::content_folder(dirs, title_paths::media_type(title_id), title_id);
    fn list(folder: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            match entry.path().is_dir() {
                true => list(&entry.path(), &format!("{name}/"), out),
                false => out.push(name),
            }
        }
    }
    let mut out = Vec::new();
    list(&folder, "", &mut out);
    out.sort();
    out
}
fn installed(dirs: &UserDirs, title_id: u64, name: &str) -> Vec<u8> {
    let folder = title_paths::content_folder(dirs, title_paths::media_type(title_id), title_id);
    std::fs::read(folder.join(name)).unwrap()
}

#[test]
fn installs_updates_and_uninstalls() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let (first, second, third) = (ncch(GAME, 0, 1), ncch(GAME, 0, 2), ncch(GAME, 0, 3));
    let path = folder
        .file("1.cia", &cia(GAME, 0x10, &[part(5, first.clone()), part(6, second.clone()), part(7, first.clone())]));
    assert_eq!(check_cia(&path), (InstallStatus::Success, false, false));
    assert_eq!(
        cia_info(&path).unwrap().0,
        TitleInfo { title_id: GAME, size: 0x9600, version: 0x10, unused: 0, kind: 0x40 }
    );
    let mut seen = Vec::new();
    let status = install_cia(&dirs, &path, &mut |done, total| {
        seen.push((done, total));
        true
    });
    let len = std::fs::metadata(&path).unwrap().len();
    assert_eq!((status, seen), (InstallStatus::Success, vec![(len, len)]));
    assert_eq!(installed_files(&dirs, GAME), ["00000000.tmd", "00000005.app", "00000006.app", "00000007.app"]);
    assert!(installed(&dirs, GAME, "00000006.app") == second);
    assert_eq!(
        (installed_titles(&dirs, MediaType::Sdmc), installed_tickets(&dirs)),
        (vec![GAME], vec![(GAME, TICKET)])
    );
    assert!(installed_titles(&dirs, MediaType::Nand).is_empty());
    let bundle = BundledCias::default();
    let info = TitleInfo { title_id: GAME, size: 0x3200, version: 0x10, unused: 0, kind: 0x40 };
    assert_eq!(title_infos(&dirs, &bundle, MediaType::Sdmc, &[GAME]), Ok(vec![info]));
    assert_eq!(title_infos(&dirs, &bundle, MediaType::Sdmc, &[GAME, DLC]), Err(codes::NOT_FOUND));
    assert_eq!(title_infos(&dirs, &bundle, MediaType::Nand, &[GAME]), Err(codes::NOT_FOUND));

    // An update: of the old version nothing is left that the new one does not have, also behind a content of both.
    let save = title_paths::title_path(&dirs, MediaType::Sdmc, GAME).join("data").join("save");
    std::fs::create_dir_all(save.parent().unwrap()).unwrap();
    std::fs::write(&save, b"mine").unwrap();
    let path = folder.file("2.cia", &cia(GAME, 0x20, &[part(6, third.clone()), part(8, first)]));
    assert_eq!(install(&dirs, &path), InstallStatus::Success);
    assert_eq!(installed_files(&dirs, GAME), ["00000001.tmd", "00000006.app", "00000008.app"]);
    assert!(installed(&dirs, GAME, "00000006.app") == third);
    assert_eq!(metadata(&dirs, MediaType::Sdmc, GAME, false).unwrap().title_version, 0x20);

    // Given up in the middle: the contents go, the save data stays.
    assert_eq!(install_cia(&dirs, &path, &mut |_, _| false), InstallStatus::Aborted);
    assert_eq!(installed_files(&dirs, GAME), Vec::<String>::new());
    assert_eq!(std::fs::read(&save).unwrap(), b"mine");

    assert_eq!(install(&dirs, &path), InstallStatus::Success);
    assert_eq!(uninstall(&dirs, MediaType::GameCard, GAME), Err(codes::INVALID_MEDIA_TYPE));
    assert_eq!(uninstall(&dirs, MediaType::Nand, GAME), Err(codes::NOT_FOUND));
    assert_eq!(uninstall(&dirs, MediaType::Sdmc, GAME), Ok(()));
    assert_eq!(uninstall(&dirs, MediaType::Sdmc, GAME), Err(codes::NOT_FOUND));
    assert!(save.exists() && installed_titles(&dirs, MediaType::Sdmc).is_empty());
}

#[test]
fn files_that_cannot_be_installed() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    assert_eq!(install(&dirs, &folder.0.join("nothing.cia")), InstallStatus::NotFound);
    assert_eq!(check_cia(&folder.0.join("nothing.cia")).0, InstallStatus::NotFound);
    let game = part(0, ncch(GAME, 0, 1));
    let whole = cia(GAME, 0, std::slice::from_ref(&game));
    for (name, data) in [("text", &b"no CIA"[..]), ("header", &whole[..0x2020])] {
        let path = folder.file(name, data);
        assert_eq!((install(&dirs, &path), check_cia(&path).0), (InstallStatus::Invalid, InstallStatus::Invalid));
    }
    // Ends early: the title is not there afterwards.
    let path = folder.file("short", &whole[..whole.len() - 1]);
    assert_eq!(install(&dirs, &path), InstallStatus::Aborted);
    // The metadata says so.
    let path = folder.file("title key", &cia(GAME, 0, &[Part { kind: Content::ENCRYPTED, ..game.clone() }]));
    assert_eq!((install(&dirs, &path), check_cia(&path).0), (InstallStatus::Encrypted, InstallStatus::Encrypted));
    // Not an NCCH: installs, but the check says no.
    let path = folder.file("other", &cia(0x0004_8005_0000_1234, 0, &[part(0, pattern(1, 0x500))]));
    assert_eq!((install(&dirs, &path), check_cia(&path).0), (InstallStatus::Success, InstallStatus::Invalid));
    assert_eq!(installed_titles(&dirs, MediaType::Nand), [0x0004_8005_0000_1234]);
    assert_eq!(installed_files(&dirs, GAME), Vec::<String>::new());
}

/// `CIA install reports ErrorEncrypted for unencrypted TMD with encrypted inner NCCH`
#[test]
fn encrypted_ncch_with_plain_metadata() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let plain = ncch(DLC, 0, 1);
    let good = folder.file("good.cia", &cia(DLC, 0, &[part(0, plain.clone())]));
    assert_eq!(install(&dirs, &good), InstallStatus::Success);
    let path = folder.file("bad.cia", &cia(DLC, 1, &[part(0, encrypt(&plain, keys(), 0, 0, None))]));
    assert_eq!((check_cia(&path).0, install(&dirs, &path)), (InstallStatus::Encrypted, InstallStatus::Encrypted));
    // The version that was there has not been touched.
    assert!(installed(&dirs, DLC, "00000000.app") == plain);
}

/// `CheckCIAToInstall skips absent contents in partial DLC CIAs`
#[test]
fn partial_dlc() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let plain = ncch(DLC, 0, 1);
    let optional = Content::OPTIONAL;
    let absent = Part { id: 1, kind: optional | Content::ENCRYPTED, data: plain.clone(), present: false };
    let path = folder.file("partial.cia", &cia(DLC, 0, &[part(0, plain.clone()), absent.clone()]));
    assert_eq!((check_cia(&path).0, install(&dirs, &path)), (InstallStatus::Success, InstallStatus::Success));
    assert_eq!(installed_files(&dirs, DLC), ["00000000.tmd", "00000000/00000000.app"]);
    let bundle = BundledCias::default();
    let exists = |index| content_exists(&dirs, &bundle, MediaType::Sdmc, DLC, index);
    assert_eq!([0, 1, 2].map(exists), [true, false, false]);
    assert!(open_content(&dirs, &bundle, MediaType::Sdmc, DLC, 0).unwrap().len() == plain.len() as u64);
    assert!(open_content(&dirs, &bundle, MediaType::Sdmc, DLC, 1).is_none());

    let encrypted = Part { kind: optional, data: encrypt(&plain, keys(), 0, 0, None), present: true, ..absent };
    let path = folder.file("bad.cia", &cia(DLC, 0, &[Part { present: false, ..part(0, plain) }, encrypted]));
    assert_eq!((check_cia(&path).0, install(&dirs, &path)), (InstallStatus::Encrypted, InstallStatus::Encrypted));
}

/// Files of any kind: which kind the real one makes depends on the user's console.
fn authorized(dirs: &UserDirs, from_cdn: bool) -> CiaWriter {
    let mut writer = CiaWriter::with_keys(dirs, MediaType::Sdmc, from_cdn, keys());
    writer.create_file = |path, for_console| {
        assert!(for_console);
        Ok(Box::new(HostFile::open(path, OpenMode::Write)?))
    };
    writer.authorize_decryption();
    writer
}
fn write_all(writer: &mut CiaWriter, data: &[u8], step: usize) -> KResult {
    let mut offset = 0;
    for part in data.chunks(step) {
        assert_eq!(writer.write(offset, part)?, part.len());
        offset += part.len() as u64;
    }
    Ok(())
}

/// Signed by [`signers`], with code or without.
fn sign_ncch(mut data: Vec<u8>, is_data: bool) -> Vec<u8> {
    let Signers { descriptor, data: data_key, program, .. } = signers();
    data[0x18D] = if is_data { 1 } else { 3 };
    let signature = if is_data {
        data_key.sign(&data[0x100..0x200])
    } else {
        put(&mut data, 0x700, &program.modulus);
        let signature = descriptor.sign(&data[0x700..0xA00]).unwrap();
        put(&mut data, 0x600, &signature);
        program.sign(&data[0x100..0x200])
    };
    put(&mut data, 0, &signature.unwrap());
    data
}
/// The header is signed as it is encrypted, and its signature makes the key.
fn shop_ncch(title_id: u64, seed: u8, is_data: bool) -> (Vec<u8>, Vec<u8>) {
    let mut plain = ncch(title_id, 0, seed);
    plain[0x18F] = 0;
    let plain = sign_ncch(plain, is_data);
    let encrypted = encrypt(&plain, keys(), 0, 0, None);
    let mut stored = plain;
    stored[0x18F] = NO_CRYPTO;
    (encrypted, stored)
}

#[test]
fn encrypted_cia_with_permission() {
    let folder = Folder::new();
    let (program, program_stored) = shop_ncch(GAME, 1, false);
    let (manual, manual_stored) = shop_ncch(GAME, 2, true);
    let encrypted = |id, data| Part { id, kind: Content::ENCRYPTED, data, present: true };
    let parts = [encrypted(0, program), encrypted(1, manual)];
    let image = cia(GAME, 1, &parts);
    for step in [0x10000, 0x33, 0x2021] {
        let dirs = folder.dirs();
        let mut writer = authorized(&dirs, false);
        write_all(&mut writer, &image, step).unwrap();
        assert!(writer.close() && writer.written() == image.len() as u64);
        assert!(installed(&dirs, GAME, "00000000.app") == program_stored, "{step:#x}");
        assert!(installed(&dirs, GAME, "00000001.app") == manual_stored, "{step:#x}");
        assert_eq!(uninstall(&dirs, MediaType::Sdmc, GAME), Ok(()));
    }
    let names = std::fs::read_dir(trust::certificates_dir(&folder.dirs())).unwrap();
    let mut names: Vec<_> = names.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["Root-CA00000001-CP00000001.cert", "Root-CA00000001-XS00000001.cert", "Root-CA00000001.cert"]);

    // The same without permission.
    let mut writer = CiaWriter::with_keys(&folder.dirs(), MediaType::Sdmc, false, keys());
    assert_eq!(write_all(&mut writer, &image, 0x1000), Err(codes::NOT_AUTHORIZED));
    assert!(!writer.close() && installed_files(&folder.dirs(), GAME).is_empty());

    // One bit of anything, and it is not installed.
    let ticket = ticket_bytes(GAME, TITLE_KEY, 0);
    let tmd = tmd_bytes(GAME, 1, &parts);
    let with = |chain: &[u8], ticket: &[u8], tmd: &[u8], parts: &[Part]| {
        let dirs = UserDirs::new(folder.0.join("other"));
        let mut writer = authorized(&dirs, false);
        let result = write_all(&mut writer, &cia_of(chain, ticket, tmd, parts), 0x1000);
        assert_eq!(writer.close(), result.is_ok());
        assert_eq!(installed_files(&dirs, GAME).is_empty(), result.is_err());
        result
    };
    let flip = |data: &[u8], at: usize| {
        let mut data = data.to_vec();
        data[at] ^= 1;
        data
    };
    let certificates = chain().concat();
    assert_eq!(with(&flip(&certificates, 0x300), &ticket, &tmd, &parts), Err(trust::VERIFICATION_FAILED));
    assert_eq!(with(&[], &ticket, &tmd, &parts), Err(trust::VERIFICATION_FAILED));
    assert_eq!(with(&certificates, &ticket, &tmd, &parts), Ok(()));
    assert_eq!(uninstall(&UserDirs::new(folder.0.join("other")), MediaType::Sdmc, GAME), Ok(()));
    assert_eq!(with(&certificates, &flip(&ticket, 0x1D0), &tmd, &parts), Err(trust::VERIFICATION_FAILED));
    assert_eq!(with(&certificates, &ticket, &flip(&tmd, 0x19D), &parts), Err(trust::VERIFICATION_FAILED));
    assert_eq!(with(&certificates, &ticket_bytes(DLC, TITLE_KEY, 0), &tmd, &parts), Err(trust::INVALID_ARGUMENT));
    assert_eq!(with(&certificates, &ticket_bytes(GAME, TITLE_KEY, 7), &tmd, &parts), Err(trust::CONSOLE_ID_MISMATCH));
    let mut bad = parts.clone();
    bad[1].data[0x2FFF] ^= 1;
    assert_eq!(with(&certificates, &ticket, &tmd, &bad), Err(trust::VERIFICATION_FAILED));
    // The hash is right, but nobody signed the NCCH.
    let bad = [encrypted(0, encrypt(&ncch(GAME, 0, 1), keys(), 0, 0, None))];
    assert_eq!(with(&certificates, &ticket, &tmd_bytes(GAME, 1, &bad), &bad), Err(trust::INVALID_NCCH));
}

#[test]
fn title_in_pieces() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let (old, new) = (ncch(GAME, 0, 1), ncch(GAME, 0, 2));
    let path = folder.file("old.cia", &cia(GAME, 1, &[part(3, old)]));
    assert_eq!(install(&dirs, &path), InstallStatus::Success);

    let optional = Part { kind: Content::OPTIONAL, ..part(6, new.clone()) };
    let parts = [part(4, new.clone()), part(5, new.clone()), optional];
    let ticket = Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap();
    let session: ImportSession = Arc::new(Mutex::new(CiaWriter::with_keys(&dirs, MediaType::Sdmc, true, keys())));
    let content = content_file(session.clone(), 0);
    let write = |file: &dyn ArchiveFile, data: &[u8]| file.write(0, data, true, false);
    assert_eq!(write(&*content, &new), Err(codes::INVALID_IMPORT_ARGUMENT));
    assert_eq!(session.lock().write(0, &new), Err(codes::INVALID_IMPORT_STATE));
    session.lock().set_ticket(&ticket).unwrap();

    // The metadata comes through a file, and a worker prepares it.
    let mut file = metadata_file(session.clone());
    let tmd = tmd_bytes(GAME, 2, &parts);
    file.write(0x100, &tmd[0x100..], true, false).unwrap();
    file.write(0, &tmd[..0x100], true, false).unwrap();
    assert_eq!(file.write(u64::from(u32::MAX), &[0], true, false), Err(errors::WRITE_BEYOND_END));
    assert_eq!((file.read(0, &mut [0]), file.size()), (Err(codes::READ_NOT_SUPPORTED), tmd.len() as u64));
    let data = (&mut *file as &mut dyn std::any::Any).downcast_mut::<MetadataFile>().unwrap().data();
    session.lock().metadata_pending = true;
    assert_eq!(write(&*content, &new), Err(codes::INVALID_IMPORT_STATE));
    let target = session.lock().target();
    let prepared = target.prepare_metadata(&data).unwrap();
    session.lock().apply_metadata(prepared).unwrap();
    session.lock().metadata_pending = false;

    let contexts = Arc::new(Mutex::new(ImportContexts::default()));
    let context = |index| ImportContent {
        content_id: 4,
        index,
        state: ImportState::WaitingForImport,
        size: new.len() as u64,
        current_size: 0,
    };
    contexts.lock().contents.insert(GAME, vec![context(0), context(1)]);
    session.lock().track(GAME, contexts.clone());
    // In turns, and with more than there is.
    let other = content_file(session.clone(), 1);
    assert_eq!(write(&*content, &new[..0x123]), Ok(0x123));
    assert_eq!(write(&*other, &pattern(0, 0x1000)), Ok(0x1000));
    assert_eq!(write(&*content, &[&new[0x123..], b"behind"].concat()), Ok(new.len() - 0x123));
    assert_eq!(write(&*content, b"behind"), Ok(0));
    assert_eq!(write(&*content_file(session.clone(), 3), b"none"), Err(codes::INVALID_IMPORT_ARGUMENT));
    // Once more from the start.
    session.lock().discard_content(1);
    assert_eq!(write(&*other, &new), Ok(new.len()));
    let sizes = contexts.lock().contents[&GAME].iter().map(|content| content.current_size).collect::<Vec<_>>();
    assert_eq!(sizes, [new.len() as u64, new.len() as u64 + 0x1000]);
    assert_eq!(contexts.lock().pending_contents(GAME), [0, 1].into());

    // The optional third one never comes. `am` says when it is done, and only then does the new version count.
    assert_eq!(metadata(&dirs, MediaType::Sdmc, GAME, false).unwrap().title_version, 1);
    session.lock().set_done();
    assert!(session.lock().close());
    assert_eq!(installed_files(&dirs, GAME), ["00000001.tmd", "00000004.app", "00000005.app"]);
    assert!(installed(&dirs, GAME, "00000005.app") == new);
    assert_eq!(write(&*content, b"late"), Err(codes::INVALID_IMPORT_STATE));

    // A content for the installed title. Given up, it does no harm.
    let mut writer = CiaWriter::with_keys(&dirs, MediaType::Sdmc, true, keys());
    let tmd = TitleMetadata::parse(&tmd).unwrap();
    let prepared = || target.clone().prepare_additional_content(tmd.clone()).unwrap();
    assert_eq!(writer.apply_additional_content(prepared()), Err(codes::INVALID_IMPORT_ARGUMENT));
    writer.set_ticket(&ticket).unwrap();
    writer.apply_additional_content(prepared()).unwrap();
    assert_eq!(writer.write_content(2, 0, &new), Ok(new.len()));
    drop(writer);
    assert_eq!(installed_files(&dirs, GAME), ["00000001.tmd", "00000004.app", "00000005.app", "00000006.app"]);

    // Cancelled before anything came: what the title has of it stays.
    let mut writer = CiaWriter::with_keys(&dirs, MediaType::Sdmc, true, keys());
    writer.set_ticket(&ticket).unwrap();
    writer.apply_additional_content(prepared()).unwrap();
    writer.discard_content(1);
    drop(writer);
    assert!(installed(&dirs, GAME, "00000005.app") == new);

    // A new version that is given up takes the title with it.
    let mut writer = CiaWriter::with_keys(&dirs, MediaType::Sdmc, true, keys());
    writer.set_metadata(&tmd.to_bytes()).unwrap();
    drop(writer);
    assert!(installed_files(&dirs, GAME).is_empty());
}

/// The program can say that it is done although it is not.
#[test]
fn unusable_update_in_pieces() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let (old, new) = (ncch(GAME, 0, 1), ncch(GAME, 0, 2));
    let path = folder.file("old.cia", &cia(GAME, 1, &[part(3, old.clone()), part(4, old.clone())]));
    assert_eq!(install(&dirs, &path), InstallStatus::Success);
    let version = || metadata(&dirs, MediaType::Sdmc, GAME, false).unwrap().title_version;
    let import = |parts: &[Part], sent: &[u16]| {
        let mut writer = CiaWriter::with_keys(&dirs, MediaType::Sdmc, true, keys());
        writer.set_ticket(&Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap()).unwrap();
        let result = writer.set_metadata(&tmd_bytes(GAME, 2, parts));
        sent.iter().for_each(|index| assert_eq!(writer.write_content(*index, 0, &new), Ok(new.len())));
        writer.set_done();
        writer.close();
        result
    };
    // Metadata that is refused.
    let encrypted = Part { kind: Content::ENCRYPTED, ..part(5, new.clone()) };
    assert_eq!(import(&[encrypted], &[]), Err(codes::NOT_AUTHORIZED));
    assert!(version() == 1 && installed(&dirs, GAME, "00000003.app") == old);
    // A content is missing.
    let parts = [part(4, old.clone()), part(5, new.clone())];
    assert_eq!(import(&parts, &[]), Ok(()));
    assert!(version() == 1 && installed(&dirs, GAME, "00000003.app") == old);
    // The other one is there from the old version.
    assert_eq!(import(&parts, &[1]), Ok(()));
    assert_eq!(
        (version(), installed_files(&dirs, GAME)),
        (2, ["00000001.tmd", "00000004.app", "00000005.app"].map(String::from).to_vec())
    );
    assert!(installed(&dirs, GAME, "00000004.app") == old);
}

#[test]
fn encrypted_title_in_pieces() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let (data, stored) = shop_ncch(GAME, 1, false);
    let content = Part { id: 0, kind: Content::ENCRYPTED, data, present: true };
    let store = Trust::new(&dirs, keys());
    store.import_certificates(&chain().concat()).unwrap();
    for is_good in [true, false] {
        let mut writer = authorized(&dirs, true);
        writer.set_ticket(&Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap()).unwrap();
        writer.set_metadata(&tmd_bytes(GAME, 1, std::slice::from_ref(&content))).unwrap();
        let mut data = encrypt_content(0, &content);
        data[0x2F00] ^= u8::from(!is_good);
        assert_eq!(writer.verify_content(1), Err(trust::INVALID_ARGUMENT));
        data.chunks(0x1777).for_each(|part| assert_eq!(writer.write_content(0, 0, part), Ok(part.len())));
        assert_eq!(writer.verify_content(0).is_ok(), is_good);
        // The first check was for a content that does not exist, so this title is lost.
        assert_eq!(writer.commit(), Err(codes::INVALID_IMPORT_STATE));

        let mut writer = authorized(&dirs, true);
        writer.set_ticket(&Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap()).unwrap();
        writer.set_metadata(&tmd_bytes(GAME, 1, std::slice::from_ref(&content))).unwrap();
        writer.write_content(0, 0, &data).unwrap();
        assert_eq!(writer.verify_content(0).is_ok(), is_good);
        assert_eq!(writer.commit().is_ok(), is_good);
        assert_eq!(installed_files(&dirs, GAME).is_empty(), !is_good);
        if is_good {
            assert!(installed(&dirs, GAME, "00000000.app") == stored);
        }
    }
}

#[test]
fn damaged_cia_through_a_file() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let image = cia(GAME, 0, &[part(0, ncch(GAME, 0, 1))]);
    let new = || -> ImportSession { Arc::new(Mutex::new(CiaWriter::with_keys(&dirs, MediaType::Sdmc, false, keys()))) };

    // The end of the header is not that of a write.
    let session = new();
    let file = cia_file(session.clone());
    let contents = image.len() - 0x3200;
    for range in [0..0x1000, 0x1000..0x2030, 0x2030..contents, contents..image.len()] {
        assert_eq!(file.write(range.start as u64, &image[range.clone()], true, false), Ok(range.len()));
    }
    assert_eq!(file.size(), image.len() as u64);
    // To close it is to install it.
    file.close();
    assert!(session.lock().close());
    assert_eq!(installed_titles(&dirs, MediaType::Sdmc), [GAME]);
    assert_eq!(uninstall(&dirs, MediaType::Sdmc, GAME), Ok(()));

    // A gap in a content.
    let session = new();
    let file = cia_file(session.clone());
    file.write(0, &image[..contents + 0x200], true, false).unwrap();
    file.write(contents as u64 + 0x400, &image[contents + 0x400..], true, false).unwrap();
    file.close();
    assert!(!session.lock().close() && installed_files(&dirs, GAME).is_empty());

    // Sizes that would need gigabytes.
    let mut bad = image.clone();
    put(&mut bad, 0xC, &0x7000_0000u32.to_le_bytes());
    assert_eq!(new().lock().write(0, &bad), Err(codes::INVALID_CIA_HEADER));
    let mut tmd = TitleMetadata::parse(&tmd_bytes(GAME, 0, &[part(0, Vec::new())])).unwrap();
    tmd.contents[0].size = 1 << 32;
    assert_eq!(new().lock().set_metadata(&tmd.to_bytes()), Err(codes::INVALID_CIA_HEADER));
    // Offsets at the end of the number range.
    assert_eq!(new().lock().write(u64::MAX, &image), Ok(image.len()));
    let session = new();
    session.lock().write(0, &image[..contents]).unwrap();
    assert_eq!(session.lock().write(u64::MAX - 4, &image), Ok(image.len()));
}

#[test]
fn compressed_files() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let plain = ncch(GAME, 0, 1);
    let path = folder.file("game.cia", &cia(GAME, 0, &[part(0, plain.clone())]));
    let compressed = folder.0.join("game.zcia");
    compress(&path, &compressed);
    assert_eq!(check_cia(&compressed), (InstallStatus::Success, true, false));
    assert_eq!(install(&dirs, &compressed), InstallStatus::Success);
    assert!(installed(&dirs, GAME, "00000000.app") == plain);

    // The other way round.
    assert_eq!(install_cia_with(&dirs, &path, true, &mut |_, _| true), InstallStatus::Success);
    let stored = Arc::new(installed(&dirs, GAME, "00000000.app"));
    assert_eq!(&stored[..4], b"Z3DS");
    let file = cal3ds_common::container::open_z3ds(stored).unwrap().unwrap();
    let mut data = vec![0; file.len() as usize];
    file.read_exact_at(0, &mut data).unwrap();
    assert!(data == plain);
    assert_eq!(installed_titles(&dirs, MediaType::Sdmc), [GAME]);
}
fn compress(from: &Path, to: &Path) {
    compress_z3ds(&HostFile::open(from, OpenMode::Read).unwrap(), to, *b"CIA\0", &mut |_, _| true).unwrap();
}

#[test]
fn bundles() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let update = title_paths::update_id(GAME);
    let (one, two) = (ncch(update, 0, 1), ncch(DLC, 0, 2));
    let optional = |id, present| Part { id, kind: Content::OPTIONAL, data: two.clone(), present };
    let plain = folder.file("b.cia", &cia(DLC, 7, &[part(0, two.clone()), optional(1, true), optional(2, false)]));
    folder.file("a.cia", &cia(update, 3, &[part(0, one.clone())]));
    compress(&folder.0.join("a.cia"), &folder.0.join("a.zcia"));
    let tar = |name: &str, names: &[&str]| {
        let path = folder.0.join(name);
        let files: Vec<_> = names.iter().map(|name| (folder.0.join(name), name.to_string())).collect();
        create_tar(&path, &files, Z3dsMetadata::default(), &mut |_, _| true).unwrap();
        path
    };
    let path = tar("bundle", &["a.zcia", "b.cia"]);
    assert_eq!(check_cia(&path), (InstallStatus::CannotCheckBundle, false, true));
    assert_eq!(check_cia(&tar("none", &[])), (InstallStatus::Invalid, false, false));

    let mut bundle = BundledCias::default();
    assert!(!bundle.register(&plain) && bundle.titles().is_empty());
    assert!(bundle.register(&path));
    let sdmc = MediaType::Sdmc;
    assert_eq!(bundle.titles(), [(update, sdmc), (DLC, sdmc)]);
    assert!(bundle.has(DLC, sdmc, None) && !bundle.has(DLC, MediaType::Nand, None) && !bundle.has(GAME, sdmc, None));
    assert!(bundle.has(DLC, sdmc, Some(2)) && !bundle.has(DLC, sdmc, Some(3)));
    assert_eq!([0, 1, 2, 3, 0x10000].map(|i| bundle.has_content(DLC, sdmc, i)), [true, true, false, false, false]);
    assert_eq!(metadata_or_bundled(&dirs, &bundle, sdmc, DLC, false).unwrap().title_version, 7);
    assert!(metadata_or_bundled(&dirs, &bundle, sdmc, DLC, true).is_none());
    assert_eq!(ticket_or_bundled(&dirs, &bundle, update, 0).unwrap().ticket_id, TICKET);
    let file = open_content(&dirs, &bundle, sdmc, update, 0).unwrap();
    let mut data = vec![0; file.len() as usize];
    file.read_exact_at(0, &mut data).unwrap();
    assert!(data == one);
    assert_eq!(title_infos(&dirs, &bundle, sdmc, &[DLC]).unwrap()[0].size, two.len() as u64);

    let lists = Arc::new(TitleLists::default());
    lists.scan_all(&dirs, &bundle, None, false);
    let expected =
        Lists { titles: [vec![], vec![update, DLC], vec![]], tickets: [(update, TICKET), (DLC, TICKET)].into() };
    assert_eq!(*lists.lock(), expected);

    // Only in this copy.
    let before = bundle.clone();
    assert!(bundle.delete_content(DLC, sdmc, 1) && !bundle.delete_content(DLC, sdmc, 1));
    assert!(!bundle.delete_content(DLC, sdmc, 2));
    assert!(!content_exists(&dirs, &bundle, sdmc, DLC, 1) && open_content(&dirs, &bundle, sdmc, DLC, 1).is_none());
    assert!(content_exists(&dirs, &before, sdmc, DLC, 1) && content_exists(&dirs, &bundle, sdmc, DLC, 0));

    // All of it installed.
    assert_eq!(install(&dirs, &path), InstallStatus::Success);
    assert!(installed(&dirs, update, "00000000.app") == one);
    lists.scan_all(&dirs, &bundle, None, true);
    assert_eq!(*lists.lock(), Lists { titles: [vec![], vec![update, DLC], vec![]], ..expected });

    // One that is encrypted spoils it, and what was there before.
    let encrypted = Part { kind: Content::ENCRYPTED, ..part(0, one) };
    folder.file("c.cia", &cia(GAME, 0, &[encrypted]));
    let bad = tar("bad", &["b.cia", "c.cia"]);
    assert!(!bundle.register(&bad) && bundle.titles().is_empty());
    assert_eq!(install(&dirs, &bad), InstallStatus::Encrypted);
}

#[test]
fn scans() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let titles = title_paths::media_title_path(&dirs, MediaType::Sdmc);
    // Names that are no title, a title without content, and one whose content is damaged.
    for name in ["00040000/123", "0004/00000000", "text/00000000", "00040000/00000001/content"] {
        std::fs::create_dir_all(titles.join(name)).unwrap();
    }
    std::fs::create_dir_all(titles.join("00040000/00000005/content")).unwrap();
    std::fs::write(titles.join("00040000/00000005/content/00000000.app"), pattern(1, 0x400)).unwrap();
    assert!(installed_titles(&dirs, MediaType::Sdmc).is_empty());
    let tickets = title_paths::ticket_folder(&dirs);
    std::fs::create_dir_all(&tickets).unwrap();
    for name in ["2.B.tik", "2.A.tik", "1.C.tik", "1.tik", "x.1.tik", "1.2.txt"] {
        std::fs::write(tickets.join(name), []).unwrap();
    }
    assert_eq!(installed_tickets(&dirs), [(1, 0xC), (2, 0xA), (2, 0xB)]);

    let card = folder.file("card.app", &ncch(GAME, 0, 1));
    let lists = Arc::new(TitleLists::default());
    lists.scan_titles(&dirs, &BundledCias::default(), Some(&card), MediaType::GameCard, false);
    lists.scan_tickets(&dirs, &BundledCias::default(), false);
    assert_eq!(lists.lock().titles[2], [GAME]);
    assert_eq!(lists.lock().tickets_of(2).collect::<Vec<_>>(), [0xA, 0xB]);
    // Without its NCSD it is no card.
    assert_eq!(game_card_info(Some(&card), GAME), Err(codes::NOT_FOUND));
    assert_eq!(game_card_info(None, GAME), Err(codes::NOT_FOUND));
    let mut image = vec![0; 0x4000];
    put(&mut image, 0x100, b"NCSD");
    put(&mut image, 0x120, &[0x20, 0, 0, 0, 25, 0, 0, 0]);
    let mut content = ncch(GAME, 0, 1);
    put(&mut content, 0x20E, &0x47u16.to_le_bytes());
    image.extend(content);
    let card = folder.file("card.cci", &image);
    let info = TitleInfo { title_id: GAME, size: 0, version: 0x1C00, unused: 0, kind: 0x40 };
    assert_eq!(game_card_info(Some(&card), GAME), Ok(info));
    assert_eq!(game_card_info(Some(&card), DLC), Err(codes::NOT_FOUND));
    assert_eq!(game_card_title(&card), Some(GAME));

    // After the end nothing is scanned, and nobody waits.
    lists.stop();
    lists.scan_titles(&dirs, &BundledCias::default(), None, MediaType::GameCard, false);
    assert_eq!(lists.lock().titles[2], [GAME]);
}

#[test]
fn tickets() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let data = Arc::new(Mutex::new(Vec::new()));
    let file = ticket_file(data.clone());
    let ticket = ticket_bytes(GAME, TITLE_KEY, 0);
    file.write(4, &ticket[4..], true, false).unwrap();
    file.write(0, &ticket[..4], true, false).unwrap();
    assert_eq!((file.size(), file.set_size(0)), (ticket.len() as u64, false));
    assert_eq!(commit_ticket(&dirs, &data.lock(), false), Ok((GAME, TICKET)));
    assert_eq!(std::fs::read(title_paths::ticket_path(&dirs, GAME, TICKET)).unwrap(), ticket);

    assert_eq!(commit_ticket(&dirs, &ticket[..0x100], false), Err(ResultCode::UNKNOWN));
    let personal = ticket_bytes(GAME, TITLE_KEY, 7);
    assert_eq!(commit_ticket(&dirs, &personal, true), Err(trust::CONSOLE_ID_MISMATCH));
    assert_eq!(commit_ticket(&dirs, &personal, false), Err(ResultCode::UNKNOWN));
    // There are no certificates.
    assert_eq!(commit_ticket(&dirs, &ticket, true), Err(trust::VERIFICATION_FAILED));
}

#[test]
fn chain_of_trust() {
    let folder = Folder::new();
    let dirs = folder.dirs();
    let store = Trust::new(&dirs, keys());
    let Signers { root, ca, tickets, metadata, .. } = signers();
    let [ca_bytes, xs, cp] = chain();
    let failed = Err(trust::VERIFICATION_FAILED);
    let ticket = Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap();
    let tmd = TitleMetadata::parse(&tmd_bytes(GAME, 0, &[part(0, vec![1])])).unwrap();

    assert_eq!(store.import_certificates(&xs), failed, "without its issuer");
    let evil = certificate("Root", "CA00000001", tickets, tickets);
    assert_eq!(store.import_certificates(&evil), failed, "not from the root");
    let evil = certificate("Root", "XS00000001", tickets, root);
    assert_eq!(store.import_certificates(&evil), failed, "the root issues only CAs");
    let evil = certificate(CA, "../../up", tickets, ca);
    assert_eq!(store.import_certificates(&[&ca_bytes[..], &evil].concat()), failed, "a name that is a path");
    assert_eq!(store.import_certificates(&[&ca_bytes[..], &xs, &cp[..0x100]].concat()), failed, "cut");
    let (a, b) = (certificate("B", "A", tickets, metadata), certificate("A", "B", metadata, tickets));
    assert_eq!(store.import_certificates(&[a, b].concat()), failed, "a circle");
    assert!(!trust::certificates_dir(&dirs).exists(), "all or nothing");
    assert_eq!(Trust::new(&dirs, &Keys::parse("")).import_certificates(&ca_bytes), failed, "no root key");
    assert_eq!(store.verify_ticket(&ticket), failed);

    // They can issue each other, whatever their order.
    assert_eq!(store.import_certificates(&[&xs[..], &ca_bytes].concat()), Ok(()));
    assert_eq!(store.import_certificates(&cp), Ok(()), "from an installed one");
    assert_eq!((store.verify_ticket(&ticket), store.verify_metadata(&tmd)), (Ok(()), Ok(())));

    // Each for its own kind of data only.
    let mut other = ticket.clone();
    other.issuer = format!("{CA}-CP00000001");
    assert_eq!(store.verify_ticket(&other), failed);
    let mut other = ticket.clone();
    other.signature_type = signature_type::RSA_2048_SHA1;
    assert_eq!(store.verify_ticket(&other), Err(trust::INVALID_SIGNATURE_TYPE));
    let mut other = ticket.clone();
    other.format_version = 0;
    assert_eq!(store.verify_ticket(&other), Err(trust::INVALID_TICKET_VERSION));
    let mut other = ticket.clone();
    other.title_version = 9;
    assert_eq!(store.verify_ticket(&Ticket::parse(&other.to_bytes()).unwrap()), failed);
    let mut other = tmd.clone();
    other.signature_type = signature_type::RSA_4096_SHA256;
    assert_eq!(store.verify_metadata(&other), Err(trust::INVALID_SIGNATURE_TYPE));
    let mut other = tmd.clone();
    other.format_version = 0;
    assert_eq!(store.verify_metadata(&other), Err(trust::INVALID_METADATA_VERSION));

    // A file under the name of another.
    let folder = trust::certificates_dir(&dirs);
    std::fs::copy(folder.join("Root-CA00000001-CP00000001.cert"), folder.join("Root-CA00000001-XS00000001.cert"))
        .unwrap();
    let ticket = Ticket::parse(&ticket_bytes(GAME, TITLE_KEY, 0)).unwrap();
    assert_eq!(store.verify_ticket(&ticket), failed);
    // It is not good, so an import puts the right one there.
    assert_eq!(store.import_certificates(&xs), Ok(()));
    assert_eq!(store.verify_ticket(&ticket), Ok(()));
    assert_eq!(std::fs::read(folder.join("Root-CA00000001-XS00000001.cert")).unwrap(), xs);
    assert_eq!(Certificate::parse(&xs).unwrap().0.full_name(), "Root-CA00000001-XS00000001");
}

#[test]
fn signatures_of_an_ncch() {
    let check = |data: &[u8]| {
        trust::verify_ncch_with(keys(), &bytemuck::pod_read_unaligned(&data[..0x200]), &data[0x200..0xA00])
    };
    for is_data in [true, false] {
        let good = sign_ncch(ncch(GAME, 0, 1), is_data);
        assert_eq!(check(&good), Ok(()));
        for at in [0, 0x100, 0x1FF] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert_eq!(check(&bad), Err(trust::INVALID_NCCH), "{at:#x}");
        }
        // Only a program needs its extended header, and there only the access descriptor counts.
        for (at, counts) in [(0x5FF, false), (0x600, true), (0x700, true), (0x9FF, true)] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert_eq!(check(&bad).is_err(), counts && !is_data, "{at:#x}");
        }
        let header = bytemuck::pod_read_unaligned(&good[..0x200]);
        assert_eq!(trust::verify_ncch_with(keys(), &header, &[]).is_ok(), is_data);
    }
}

#[test]
fn numbers_the_guest_sees() {
    // From the C++, as the console prints them.
    let expected = [
        (codes::INVALID_CIA_HEADER, 0xD8E0_8068),
        (codes::INVALID_IMPORT_STATE, 0xD8A0_8004),
        (codes::INVALID_IMPORT_ARGUMENT, 0xD8E0_8004),
        (codes::NOT_AUTHORIZED, 0xD8A0_83EA),
        (codes::NOT_FOUND, 0xD8A0_83FA),
        (codes::INVALID_MEDIA_TYPE, 0xE0E0_83ED),
    ];
    for (code, number) in expected {
        assert_eq!(code.0, number, "{number:#X}");
    }
    let title = ImportTitle { title_id: GAME, version: 0x102, state: ImportState::Deleting, kind: 0x40, size: 9 };
    assert_eq!(hex(&title.to_bytes()), "000a700f0000040002010500400000000900000000000000");
    let content =
        ImportContent { content_id: 0xA1B2, index: 3, state: ImportState::WaitingForCommit, size: 5, current_size: 4 };
    assert_eq!(hex(&content.to_bytes()), "b2a100000300030005000000000000000400000000000000");
}
