// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.

use super::*;
use crate::aes_keys::Keys;
use crate::aes_keys::tests::hex;
use crate::ecc;
use crate::rsa::RsaKey;
use crate::unique::UniqueData;
use aes::cipher::BlockEncryptMut;
use cal3ds_common::files::FileLayer;
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::sync::Arc;

const TITLE: u64 = 0x0004_0000_00AB_CDEF;
const TICKET: u64 = 0x1122_3344_5566_7788;

fn unhex<const N: usize>(text: &str) -> [u8; N] {
    std::array::from_fn(|i| u8::from_str_radix(&text[2 * i..][..2], 16).unwrap())
}
fn name(text: &str) -> [u8; 0x40] {
    let mut out = [0; 0x40];
    put(&mut out, 0, text.as_bytes());
    out
}
/// Type, signature and padding.
fn signature(kind: u32) -> Vec<u8> {
    let mut out = kind.to_be_bytes().to_vec();
    out.resize(4 + signature_size(kind).unwrap(), 0xEE);
    out.resize(out.len().next_multiple_of(0x40), 0);
    out
}

/// A content index with these index headers: data offset, entries, size of an entry, type.
fn content_index(headers: &[[u32; 4]], fields: &[(u16, &[u16])]) -> Vec<u8> {
    let mut out = vec![0; 0x14];
    for [offset, count, size, kind] in headers {
        out.extend([offset, count, size, &(count * size)].iter().flat_map(|value| value.to_be_bytes()));
        out.extend((*kind << 16).to_be_bytes());
    }
    for (start, rights) in fields {
        let mut field = [0; 0x84];
        put(&mut field, 2, &start.to_be_bytes());
        rights.iter().for_each(|bit| field[4 + usize::from(bit / 8)] |= 1 << (bit % 8));
        out.extend(field);
    }
    let len = out.len() as u32;
    put(&mut out, 0, &[0, 1, 0, 0x14]);
    put(&mut out, 4, &len.to_be_bytes());
    put(&mut out, 8, &0x14u32.to_be_bytes());
    put(&mut out, 0xC, &(headers.len() as u16).to_be_bytes());
    put(&mut out, 0xE, &0x14u16.to_be_bytes());
    out
}
fn ticket_image(kind: u32, console_id: u32, title_key: [u8; 16], index: &[u8]) -> Vec<u8> {
    let mut body = [0; 0x164];
    put(&mut body, 0, b"Root-CA00000003-XS0000000c");
    put(&mut body, 0x40, &unhex::<60>(EPHEMERAL));
    put(&mut body, 0x7C, &[1, 2, 3]);
    put(&mut body, 0x7F, &title_key);
    put(&mut body, 0x90, &TICKET.to_be_bytes());
    put(&mut body, 0x98, &console_id.to_be_bytes());
    put(&mut body, 0x9C, &TITLE.to_be_bytes());
    put(&mut body, 0xA6, &0x0412u16.to_be_bytes());
    put(&mut body, 0xB0, &[4, 5]);
    put(&mut body, 0xDC, &0xABCDu32.to_be_bytes());
    put(&mut body, 0x124, &[0, 0, 0, 4]);
    [&signature(kind), &body[..], index].concat()
}
fn rights_ticket(index: Vec<u8>) -> Ticket {
    Ticket::parse(&ticket_image(signature_type::RSA_2048_SHA256, 0, [0; 16], &index)).unwrap()
}

// The keys were made with OpenSSL, and the title key was wrapped with Python (`cryptography`): plain key 00..0F, common
// key, then the start of the SHA-1 of OpenSSL's shared secret.
const CONSOLE_KEY: &str = "0023fbb89631b967fd523c8e2b493d5c6a202c3b02976595cd18b828692d";
const EPHEMERAL: &str = "011e9bbcb3f57ff860bd6a12c640c8f10176ec898bf3d89120640045810d00fdda56079636d40beb7536ecb9a9c43e30b1\
                         4dc59d3a428fc976b3c2a7";
const COMMON_ONLY: &str = "65916203101bb0f5367f8ba5ecae4736";
const PERSONAL: &str = "7a76dfa247e10b6fe5a554782bcf123d";

fn console(device_id: u32) -> UniqueData {
    let unsigned = ecc::Signature::from_bytes(&[0; 60]);
    let key = ecc::PrivateKey::new(&unhex::<30>(CONSOLE_KEY), true);
    UniqueData {
        otp: Some(Otp {
            device_id,
            system_type: 0,
            certificate_expiration: 0,
            certificate_private_key: [0; 0x20],
            certificate_signature: [0; 0x3C],
        }),
        console_certificate: Some(Certificate::from_private_key([0; 0x40], [0; 0x40], 0, key, unsigned)),
        ..Default::default()
    }
}

#[test]
fn title_key_of_a_personal_ticket() {
    let index = content_index(&[], &[]);
    let image = ticket_image(signature_type::RSA_2048_SHA256, 0xBEEF, unhex(PERSONAL), &index);
    let mut ticket = Ticket::parse(&image).unwrap();
    assert!(ticket.is_personal(&console(0xBEEF)));
    assert!(!ticket.is_personal(&console(0xBEEE)) && !ticket.is_personal(&UniqueData::default()));

    let before = ticket.clone();
    assert!(ticket.fix_up_title_key(&console(0xBEEE)).is_err());
    assert!(ticket.fix_up_title_key(&UniqueData::default()).is_err());
    assert_eq!(ticket, before);
    ticket.fix_up_title_key(&console(0xBEEF)).unwrap();
    assert_eq!(hex(&ticket.title_key), COMMON_ONLY);
    // It is saved and verified that way.
    let fixed = ticket_image(signature_type::RSA_2048_SHA256, 0xBEEF, unhex(COMMON_ONLY), &index);
    assert_eq!((ticket.to_bytes(), &ticket.signed_data()[..]), (fixed.clone(), &fixed[0x140..]));

    // As in the test of `aes_keys`.
    let pattern = |factor: u8, start: u8| {
        hex(&std::array::from_fn::<u8, 16, _>(|i| (i as u8).wrapping_mul(factor).wrapping_add(start)))
    };
    let keys = |index| {
        let [x, y, constant] = [pattern(17, 3), pattern(29, 200), pattern(245, 255)];
        Keys::parse(&format!(":AES\nslot0x3DKeyX={x}\ncommon{index}={y}\ngeneratorConstant={constant}\n"))
    };
    assert_eq!(ticket.title_key_with(&keys(5)), Some(std::array::from_fn(|i| i as u8)));
    assert_eq!(ticket.title_key_with(&keys(4)), None);
    ticket.common_key_index = 6;
    assert_eq!(ticket.title_key_with(&keys(5)), None);
}

#[test]
fn common_ticket() {
    use signature_type::*;
    let index = content_index(&[], &[]);
    for kind in [RSA_4096_SHA1, RSA_2048_SHA1, RSA_4096_SHA256, RSA_2048_SHA256] {
        let image = ticket_image(kind, 0, [7; 16], &index);
        let mut ticket = Ticket::parse(&[&image[..], b"behind"].concat()).unwrap();
        assert_eq!((ticket.signature_type, ticket.signature.len()), (kind, signature_size(kind).unwrap()));
        assert_eq!((&ticket.issuer[..], ticket.format_version), ("Root-CA00000003-XS0000000c", 1));
        assert_eq!((ticket.ticket_id, ticket.title_id, ticket.title_version), (TICKET, TITLE, 0x0412));
        assert_eq!((ticket.console_id, ticket.common_key_index, ticket.title_key), (0, 5, [7; 16]));
        assert_eq!((ticket.to_bytes(), ticket.loaded_size()), (image.clone(), image.len() + 6));
        assert!(!ticket.is_personal(&console(0)));
        ticket.fix_up_title_key(&UniqueData::default()).unwrap();
        assert_eq!(ticket.to_bytes(), image);
        ticket.issuer = "Root".into();
        assert_eq!(ticket.signed_data()[..0x40], name("Root"));
    }
    // Read from 0x40, written to 0x80.
    let image = ticket_image(ECDSA_SHA256, 0, [7; 16], &index);
    let written = Ticket::parse(&image).unwrap().to_bytes();
    assert_eq!(
        (&written[..0x40], &written[0x40..0x80], &written[0x80..]),
        (&image[..0x40], &[0; 0x40][..], &image[0x40..])
    );
}

#[test]
fn rights() {
    const FIELD: u32 = 0x84;
    let first = |count: u32| 0x14 + 0x14 * count;
    let without = rights_ticket(content_index(&[], &[]));
    assert!(without.has_rights(0) && without.has_rights(255) && !without.has_rights(256));

    let fields: &[(u16, &[u16])] = &[(0, &[0, 9, 1023]), (1024, &[1]), (4096, &[0])];
    let ticket = rights_ticket(content_index(&[[first(1), 3, FIELD, 3]], fields));
    let with: Vec<u16> = (0..=u16::MAX).filter(|content| ticket.has_rights(*content)).collect();
    assert_eq!(with, [0, 9, 1023, 1025, 4096]);
    // A field that starts behind the content ends the search.
    let ticket = rights_ticket(content_index(&[[first(1), 2, FIELD, 3]], &[(100, &[0]), (0, &[5, 100])]));
    assert!(!ticket.has_rights(5) && ticket.has_rights(100));
    // Other headers do not count, whatever is in them; two for rights are read one after the other.
    let headers =
        [[u32::MAX, 9, FIELD, 2], [u32::MAX, 9, 0x80, 3], [first(4), 1, FIELD, 3], [first(4) + FIELD, 1, FIELD, 3]];
    let ticket = rights_ticket(content_index(&headers, &[(0, &[1]), (1024, &[2])]));
    assert!(ticket.has_rights(1) && ticket.has_rights(1026) && !ticket.has_rights(0));

    // Damaged: nothing, not even what a good header before it allows.
    let good = [first(2), 1, FIELD, 3];
    for bad in [[first(2), 2, FIELD, 3], [first(2) + FIELD + 1, 0, FIELD, 3], [u32::MAX, 1, FIELD, 3]] {
        assert!(!rights_ticket(content_index(&[good, bad], &[(0, &[0])])).has_rights(0), "{bad:x?}");
    }
    // 65535 headers for the same 2000 entries, which would take a gigabyte if they were put together.
    let shared = content_index(&vec![[first(0xFFFF), 2000, FIELD, 3]; 0xFFFF], &vec![(0, &[0][..]); 2000]);
    assert!(!rights_ticket(shared).has_rights(0));
    let good = content_index(&[[first(1), 1, FIELD, 3]], &[(0, &[0])]);
    assert!(rights_ticket(good.clone()).has_rights(0));
    for at in [1, 3, 7, 8, 0xC, 0xF] {
        let mut bad = good.clone();
        bad[at] ^= 0x80;
        assert!(!rights_ticket(bad).has_rights(0), "{at}");
    }
    assert!(!rights_ticket(vec![0, 1, 0, 0x14, 0, 0, 0, 8]).has_rights(0));
    assert!(!Ticket::default().has_rights(0));
}

fn tmd() -> TitleMetadata {
    let mut body = vec![0; 0x9C4];
    put(&mut body, 0, b"Root-CA00000003-CP0000000b");
    put(&mut body, 0x40, &[1, 2, 3, 4]);
    put(&mut body, 0x44, &0x0004_0138_0000_0002u64.to_be_bytes());
    put(&mut body, 0x4C, &TITLE.to_be_bytes());
    put(&mut body, 0x54, &0x40u32.to_be_bytes());
    put(&mut body, 0x58, &0x1234u16.to_be_bytes());
    put(&mut body, 0x5A, &0x80000u32.to_be_bytes());
    put(&mut body, 0x5E, &0x99u32.to_be_bytes());
    put(&mut body, 0x98, &7u32.to_be_bytes());
    put(&mut body, 0x9C, &0x0412u16.to_be_bytes());
    // A second info, which saving takes out.
    put(&mut body, 0xC4 + 0x24, &[1; 0x24]);
    let mut tmd = TitleMetadata::parse(&[signature(signature_type::RSA_2048_SHA256), body].concat()).unwrap();
    tmd.contents = (0..3)
        .map(|i| Content {
            id: u32::from(i) + 0x10,
            index: u16::from(i) * 3,
            kind: if i == 0 { 0 } else { Content::OPTIONAL | Content::ENCRYPTED },
            size: 0x1000 * (u64::from(i) + 1),
            hash: [i + 1; 0x20],
        })
        .collect();
    tmd
}

#[test]
fn title_metadata() {
    let made = tmd();
    assert!(!made.hashes_match());
    let image = made.to_bytes();
    // From Python, `struct` and `hashlib`.
    assert_eq!(image.len(), 2964);
    assert_eq!(hex(&Sha256::digest(&image)), "de712549355ae2fee7de670a75da91da9e6315b40676c142913ada78c79c40cd");

    let read = TitleMetadata::parse(&[&image[..], b"behind"].concat()).unwrap();
    assert_eq!(
        (read.contents.clone(), read.to_bytes(), read.signed_data()),
        (made.contents, image.clone(), &image[0x140..0x204])
    );
    assert_eq!((&read.issuer[..], read.format_version), ("Root-CA00000003-CP0000000b", 1));
    assert_eq!((read.system_version, read.title_id, read.title_type), (0x0004_0138_0000_0002, TITLE, 0x40));
    assert_eq!((read.save_size, read.title_version, read.boot_content), (0x80000, 0x0412, 0));
    assert_eq!(read.contents.iter().map(Content::is_optional).collect::<Vec<_>>(), [false, true, true]);
    assert_eq!(read.content_iv(2), [0, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!((read.content_iv(3), read.combined_size(None)), ([0; 16], 0x6000));
    assert!(read.has_encrypted_content(None));

    // Every byte behind the signed part is covered by a hash.
    assert!(read.hashes_match());
    for at in (0x140 + 0xA4..image.len()).filter(|at| !(0x204 + 0x24..0x204 + 0x900 - 8).contains(at)) {
        let mut bad = image.clone();
        bad[at] ^= 1;
        assert!(!TitleMetadata::parse(&bad).unwrap().hashes_match(), "{at:#x}");
    }

    let mut unknown = read.clone();
    unknown.signature_type = 0;
    assert!(unknown.to_bytes().is_empty() && unknown.save(std::path::Path::new("never made")).is_err());
    assert!(TitleMetadata::default().signed_data().is_empty());

    // An ECDSA signature takes 0x40 bytes here, when reading and when writing.
    let elliptic = [signature(signature_type::ECDSA_SHA256), image[0x140..].to_vec()].concat();
    assert_eq!(TitleMetadata::parse(&elliptic).unwrap().to_bytes(), elliptic);
}

/// Saving makes only one content info, but the shop has titles with more.
#[test]
fn several_content_infos() {
    let image = tmd().to_bytes();
    let (body, chunks) = (0x140, 0x140 + 0x9C4);
    let with_infos = |infos: &[(u16, u16)]| {
        let mut image = image.clone();
        image[body + 0xC4..chunks].fill(0);
        for (i, (first, count)) in infos.iter().enumerate() {
            let range =
                chunks + 0x30 * usize::from(*first)..(chunks + 0x30 * usize::from(first + count)).min(image.len());
            let hash = Sha256::digest(image.get(range).unwrap_or_default());
            let at = body + 0xC4 + 0x24 * i;
            put(&mut image, at, &first.to_be_bytes());
            put(&mut image, at + 2, &count.to_be_bytes());
            put(&mut image, at + 4, &hash);
        }
        let hash = Sha256::digest(&image[body + 0xC4..chunks]);
        put(&mut image, body + 0xA4, &hash);
        TitleMetadata::parse(&image).unwrap().hashes_match()
    };
    assert!(with_infos(&[(0, 3)]) && with_infos(&[(0, 1), (1, 2)]));
    for bad in
        [&[][..], &[(0, 2)], &[(0, 1), (2, 1)], &[(1, 2)], &[(0, 1), (0, 2)], &[(0, 4)], &[(0, 1), (0, 0), (1, 2)]]
    {
        assert!(!with_infos(bad), "{bad:?}");
    }
}

struct Spec {
    present: bool,
    encrypted: bool,
}
const PLAIN: Spec = Spec { present: true, encrypted: false };
/// What `BuildSyntheticCia` of the C++ tests makes, with contents of different sizes and, if asked for, metadata.
fn cia_image(specs: &[Spec], metadata: usize) -> Vec<u8> {
    let ticket = ticket_image(signature_type::RSA_2048_SHA256, 0, [0; 16], &content_index(&[], &[]));
    let mut tmd = tmd();
    tmd.contents.clear();
    let mut header = vec![0; 0x2020];
    let mut contents = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let size = 0x200 + 0x10 * i;
        tmd.contents.push(Content {
            id: i as u32,
            index: i as u16,
            kind: if spec.encrypted { Content::ENCRYPTED } else { 0 },
            size: size as u64,
            hash: [0; 0x20],
        });
        if spec.present {
            header[0x20 + i / 8] |= 0x80 >> (i % 8);
            contents.extend(vec![i as u8 + 1; size]);
        }
    }
    let tmd = tmd.to_bytes();
    for (at, size) in
        [(0, 0x2020), (8, 5), (0xC, ticket.len()), (0x10, tmd.len()), (0x14, metadata), (0x18, contents.len())]
    {
        put(&mut header, at, &(size as u32).to_le_bytes());
    }
    let mut extra = vec![0; metadata];
    if metadata >= 0x400 {
        put(&mut extra, 0, &TITLE.to_le_bytes());
        put(&mut extra, 0x178, &9u64.to_le_bytes());
        put(&mut extra, 0x300, &2u32.to_le_bytes());
    }
    let mut out = Vec::new();
    for section in [&header[..], b"certs", &ticket, &tmd, &contents, &extra] {
        out.resize(out.len().next_multiple_of(0x40), 0);
        out.extend_from_slice(section);
    }
    out
}
fn open(image: Vec<u8>) -> LoadResult<Cia> {
    Cia::open(Arc::new(image))
}

#[test]
fn cia() {
    let image = cia_image(&[PLAIN, Spec { present: false, encrypted: true }, PLAIN], 0x400);
    let cia = open(image.clone()).unwrap();
    assert_eq!((cia.ticket.title_id, cia.tmd.title_id, cia.core_version), (TITLE, TITLE, 2));
    assert_eq!((cia.dependencies.len(), cia.dependencies[0], cia.dependencies[0x2F]), (0x30, TITLE, 9));
    assert!(cia.smdh.is_none());

    let start = cia.layout.contents.0;
    assert_eq!((cia.layout.certificates, cia.layout.ticket.0), ((0x2040, 5), 0x2080));
    assert_eq!(cia.layout.contents.1, 0x420);
    assert_eq!(cia.layout.metadata, ((start + 0x420).next_multiple_of(0x40), 0x400));
    // The one that is not there takes no room, and that it would be encrypted does not matter.
    assert_eq!(
        [0, 1, 2, 3].map(|i| cia.content(i)),
        [Some((start, 0x200)), Some((start + 0x200, 0)), Some((start + 0x200, 0x220)), None]
    );
    assert_eq!((cia.tmd.combined_size(Some(&cia.layout)), cia.tmd.combined_size(None)), (0x420, 0x630));
    assert!(!cia.tmd.has_encrypted_content(Some(&cia.layout)) && cia.tmd.has_encrypted_content(None));

    let file = cia.content_file(2).unwrap();
    assert_eq!((file.len(), file.layers()), (0x220, vec![FileLayer::Range]));
    let mut out = [0; 0x20];
    assert_eq!((file.read_at(0x210, &mut out).unwrap(), &out[..0x11]), (0x10, &[&[3; 0x10][..], &[0]].concat()[..]));
    assert_eq!(file.read_at(0x220, &mut out).unwrap(), 0);
    assert_eq!(file.read_at(u64::MAX, &mut out).unwrap(), 0);
    for missing in [1, 3, usize::MAX] {
        assert_eq!(cia.content_file(missing).err(), Some(LoadError::Error));
    }
    // The contents end early (0x30 bytes of padding follow them): the CIA opens, the last content does not.
    let without = cia_image(&[PLAIN, PLAIN], 0);
    let cut = open(without[..without.len() - 0x31].to_vec()).unwrap();
    assert!(cut.content_file(0).is_ok() && cut.content_file(1).is_err());
    assert_eq!(cut.dependencies, [0; 0x30]);

    // The metadata must be whole even if its size says less.
    let mut short = image.clone();
    put(&mut short, 0x14, &[1, 0]);
    assert!(open(short.clone()).is_ok());
    short.pop();
    assert!(open(short).is_err());
}

#[test]
fn encrypted_cia() {
    let cia = open(cia_image(&[PLAIN, Spec { present: true, encrypted: true }], 0)).unwrap();
    assert!(cia.tmd.has_encrypted_content(Some(&cia.layout)));
    assert_eq!(cia.content_file(0).err(), Some(LoadError::Encrypted));
}

#[test]
#[ignore = "needs fs-ncch-container"]
fn cia_with_an_icon() {
    let mut image = cia_image(&[PLAIN], 0x400 + 0x36C0);
    let at = image.len() - 0x36C0;
    put(&mut image, at, b"SMDH");
    image[at + 0x2000] = 7;
    assert_eq!(open(image.clone()).unwrap().smdh.unwrap().raw(), &image[at..]);
}

#[test]
fn content_bits() {
    let mut header = vec![0; 0x2020];
    put(&mut header, 0x20, &[0x80, 0x01]);
    header[0x201F] = 0x01;
    let layout = CiaLayout::parse(&header).unwrap();
    let present: Vec<u16> = (0..=u16::MAX).filter(|index| layout.is_present(*index)).collect();
    assert_eq!(present, [0, 15, 0xFFFF]);
    assert!(CiaLayout::parse(&header[1..]).is_err());
}

/// Nothing a file can say makes the parsers panic or take more memory than there is data.
#[test]
fn damaged_files() {
    fn use_all(data: Vec<u8>) {
        if let Ok(cia) = open(data) {
            let _ = (cia.tmd.hashes_match(), cia.tmd.to_bytes(), cia.ticket.to_bytes(), cia.tmd.combined_size(None));
            for i in 0..4 {
                let _ = (cia.ticket.has_rights(i as u16 * 1000), cia.tmd.content_iv(i));
                if let Ok(file) = cia.content_file(i) {
                    assert!(file.read_at(0, &mut [0; 0x400]).is_ok());
                }
            }
        }
    }
    let image = cia_image(&[PLAIN, PLAIN], 0x400);
    for len in (0..image.len()).step_by(7).chain(image.len() - 0x40..image.len()) {
        assert!(open(image[..len].to_vec()).is_err(), "{len:#x}");
    }
    let mut state = 1u64;
    for _ in 0..3000 {
        let mut bad = image.clone();
        for _ in 0..3 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            // The bits of the contents are most of the header, so look elsewhere half of the time.
            let at = (state >> 33) as usize % if state >> 63 == 0 { 0x20 } else { image.len() - 0x2000 };
            bad[if at < 0x20 { at } else { at + 0x2000 }] = (state >> 24) as u8;
        }
        use_all(bad);
    }
    let mut huge = image.clone();
    huge[0xC..0x14].fill(0xFF);
    assert!(open(huge).is_err());
    let mut wraps = cia_image(&[PLAIN], 0);
    wraps[0x18..0x20].fill(0xFF);
    use_all(wraps);

    let mut index = content_index(&[[0x28, 1, 0x84, 3]], &[(0, &[0])]);
    for ticket in [
        ticket_image(signature_type::RSA_4096_SHA256, 0, [0; 16], &index),
        ticket_image(signature_type::ECDSA_SHA256, 0, [0; 16], &index),
    ] {
        (0..ticket.len()).for_each(|len| assert!(Ticket::parse(&ticket[..len]).is_err()));
    }
    for at in 0..0x28 {
        for value in [0, 0x7F, 0xFF] {
            let before = std::mem::replace(&mut index[at], value);
            let ticket = ticket_image(signature_type::RSA_2048_SHA256, 0, [0; 16], &index);
            let _ = Ticket::parse(&ticket).map(|ticket| ticket.has_rights(0));
            index[at] = before;
        }
    }
    let tmd = tmd().to_bytes();
    (0..tmd.len()).for_each(|len| {
        let expected = if len < 0x140 + 0x9C4 { LoadError::Error } else { LoadError::InvalidFormat };
        assert_eq!(TitleMetadata::parse(&tmd[..len]), Err(expected));
    });
    assert!(Ticket::parse(&[0, 1, 0, 6].repeat(0x400)).is_err());
}

/// A key from two Mersenne primes, so that nothing has to search for primes. Its numbers are shorter than the fields.
fn rsa_key(p: u32, q: u32) -> RsaKey {
    let one = BigUint::from(1u8);
    let [p, q] = [p, q].map(|bits| (&one << bits) - &one);
    let exponent = BigUint::from(0x10001u32);
    let private = exponent.modinv(&((&p - &one) * (&q - &one))).unwrap();
    RsaKey { modulus: (p * q).to_bytes_be(), exponent: exponent.to_bytes_be(), private: Some(private.to_bytes_be()) }
}
fn padded(value: &[u8], size: usize) -> Vec<u8> {
    [&vec![0; size - value.len()], value].concat()
}
fn rsa_certificate(key_type: u32, size: usize, key: &RsaKey) -> Vec<u8> {
    let mut out = vec![0; 0x88];
    put(&mut out, 0, &name("Root"));
    put(&mut out, 0x40, &key_type.to_be_bytes());
    put(&mut out, 0x44, &name("CA00000003"));
    put(&mut out, 0x84, &0x6000_0000u32.to_be_bytes());
    out.extend(padded(&key.modulus, size));
    out.extend(padded(&key.exponent, 4));
    // Not zero, and signed as well.
    out.extend([0xAA; 0x34]);
    out
}

#[test]
fn certificates_with_rsa_keys() {
    use signature_type::*;
    for (key_type, kind, sha1, size, key) in [
        (public_key_type::RSA_4096, RSA_4096_SHA256, RSA_4096_SHA1, 0x200, rsa_key(2281, 1279)),
        (public_key_type::RSA_2048, RSA_2048_SHA256, RSA_2048_SHA1, 0x100, rsa_key(1279, 607)),
    ] {
        let body = rsa_certificate(key_type, size, &key);
        let rs = padded(&key.sign(&body).unwrap(), size);
        let mut image = [&kind.to_be_bytes()[..], &rs].concat();
        image.resize(image.len().next_multiple_of(0x40), 0);
        image.extend(&body);
        // Two in a row, as `am` gets them.
        let (certificate, taken) = Certificate::parse(&image.repeat(2)).unwrap();
        assert_eq!((taken, certificate.signed_data()), (image.len(), body.clone()));
        assert_eq!((certificate.key_type, certificate.expiration), (key_type, 0x6000_0000));
        assert_eq!((&certificate.issuer_text()[..], &certificate.full_name()[..]), ("Root", "Root-CA00000003"));
        // Its own issuer.
        assert!(certificate.verify_issued_by(&certificate));
        assert!(certificate.verify_signature(kind, &rs, &body));
        assert!(!certificate.verify_signature(kind, &rs, &body[1..]));
        assert!(
            !certificate.verify_signature(sha1, &rs, &body) && !certificate.verify_signature(kind, &rs[1..], &body)
        );
        assert!(certificate.sign(&body).is_none() && certificate.ecc_public_key().is_none());

        // Written with zeros behind the key.
        let written = certificate.to_bytes();
        let zeros = image.len() - 0x34;
        assert_eq!((&written[..zeros], &written[zeros..]), (&image[..zeros], &[0; 0x34][..]));
        assert!(!Certificate::parse(&written).unwrap().0.verify_issued_by(&certificate));
        (0..image.len()).for_each(|len| assert!(Certificate::parse(&image[..len]).is_err()));
        let key_type = image.len() - body.len() + 0x43;
        image[key_type] = 3;
        assert!(Certificate::parse(&image).is_err());
    }
}

#[test]
fn certificates_with_elliptic_keys() {
    let unsigned = ecc::Signature::from_bytes(&[0; 60]);
    let root = Certificate::from_private_key(name("Root"), name("CT"), 1, ecc::PrivateKey::generate(), unsigned);
    let child = Certificate::issue_ecc(&root, name(&root.full_name()), name("AP"), 2).unwrap();
    assert!(child.verify_issued_by(&root) && !child.verify_issued_by(&child) && !root.verify_issued_by(&root));
    assert_eq!((child.expiration, &child.full_name()[..]), (2, "Root-CT-AP"));

    let image = child.to_bytes();
    assert_eq!((image.len(), &image[0x80..], &image[0x40..0x80]), (0x180, &child.signed_data()[..], &[0; 0x40][..]));
    let signature = child.sign(b"data").unwrap();
    assert!(
        child.verify(b"data", &signature) && !child.verify(b"other", &signature) && !root.verify(b"data", &signature)
    );
    assert_eq!(child.agree(&root.ecc_public_key().unwrap()), root.agree(&child.ecc_public_key().unwrap()));

    // The reader wants the signed part at 0x40, as the C++.
    let (read, taken) = Certificate::parse(&[&image[..0x40], &image[0x80..]].concat()).unwrap();
    assert_eq!((taken, read.to_bytes()), (0x140, image));
    assert!(
        read.verify_issued_by(&root)
            && read.sign(b"data").is_none()
            && read.agree(&root.ecc_public_key().unwrap()).is_none()
    );
    assert!(Certificate::issue_ecc(&read, name("a"), name("b"), 0).is_none());
    let mut invalid = child;
    invalid.signature_type = 0;
    assert!(invalid.to_bytes().is_empty());
}

#[test]
fn otp() {
    let (key, iv) = ([0x11; 16], [0x22; 16]);
    let plain = |version: u8| {
        let mut otp = vec![0; 0xE0];
        put(&mut otp, 0, &0xDEAD_B00Fu32.to_le_bytes());
        put(&mut otp, 4, &0xBEEFu32.to_le_bytes());
        put(&mut otp, 0x18, &[version, 1]);
        put(&mut otp, 0x20, &[1, 2, 3, 4]);
        otp[0x24..0x44].fill(5);
        otp[0x44..0x80].fill(6);
        let hash = Sha256::digest(&otp);
        otp.extend(hash);
        otp
    };
    let expected = |certificate_expiration| Otp {
        device_id: 0xBEEF,
        system_type: 1,
        certificate_expiration,
        certificate_private_key: [5; 0x20],
        certificate_signature: [6; 0x3C],
    };
    let new = Otp::parse(&plain(5), &key, &iv).unwrap();
    assert!(new == expected(0x0403_0201) && new.is_dev());
    assert!(!format!("{new:?}").contains('5'));
    assert!(Otp::parse(&plain(4), &key, &iv) == Ok(expected(0x0102_0304)));

    let mut encrypted = plain(5);
    let cipher = cbc::Encryptor::<Aes128>::new(&key.into(), &iv.into());
    cipher.encrypt_padded_mut::<NoPadding>(&mut encrypted, 0x100).unwrap();
    assert!(Otp::parse(&encrypted, &key, &iv) == Ok(new));
    assert!(Otp::parse(&encrypted, &iv, &iv).is_err());
    let mut bad = plain(5);
    bad[0x90] = 1;
    assert!(Otp::parse(&bad, &key, &iv).is_err());
    assert!(Otp::parse(&plain(5)[1..], &key, &iv).is_err());
}

#[test]
fn files() {
    let folder = std::env::temp_dir().join(format!("cal3ds-title-{}", std::process::id()));
    let path = folder.join("a/title");
    let tmd = TitleMetadata::parse(&tmd().to_bytes()).unwrap();
    tmd.save(&path).unwrap();
    assert_eq!(TitleMetadata::load(&path).as_ref(), Ok(&tmd));
    let ticket = rights_ticket(content_index(&[], &[]));
    ticket.save(&path).unwrap();
    assert_eq!(Ticket::load(&path).as_ref(), Ok(&ticket));
    assert!(TitleMetadata::load(&path).is_err() && Ticket::load(&folder).is_err());
    std::fs::remove_dir_all(folder).unwrap();
}
