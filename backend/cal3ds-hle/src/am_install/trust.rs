// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/trust_chain.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! `trust_chain`: signatures against the certificates of the user's console. None come with the app.
//!
//! These are the checks that Process9 makes. What is signed names its signer (`Root-CA00000003-XS0000000c`), whose
//! certificate is in `certs.db`, and certificates chain up to the root key. That key and those of the NCCH signatures
//! are from the user's key file; without them nothing is valid.

use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_fs::aes_keys::{self, Keys};
use cal3ds_fs::ncch::{ExHeader, NcchHeader};
use cal3ds_fs::rsa::{RsaKey, RsaSlot};
use cal3ds_fs::title::{Certificate, Ticket, TitleMetadata, signature_type};
use std::path::PathBuf;

// Process9 counts its errors from 0xD8E08065 on.
pub const INVALID_ARGUMENT: ResultCode = ResultCode(0xD8E0_8066);
pub const VERIFICATION_FAILED: ResultCode = ResultCode(0xD8E0_806A);
pub const CONSOLE_ID_MISMATCH: ResultCode = ResultCode(0xD8E0_806B);
pub const INVALID_SIGNATURE_TYPE: ResultCode = ResultCode(0xD8E0_806D);
pub const INVALID_TICKET_VERSION: ResultCode = ResultCode(0xD8E0_806F);
pub const INVALID_METADATA_VERSION: ResultCode = ResultCode(0xD8E0_8070);
pub const INVALID_NCCH: ResultCode = ResultCode(0xD8E0_8025);

/// `nand/dbs/certs.db/`. Each certificate is a file with the name that is the issuer of what it signs.
pub fn certificates_dir(dirs: &UserDirs) -> PathBuf {
    dirs.path(UserPath::Nand).join("dbs").join("certs.db")
}
/// Stores certificates that follow each other, as in a CIA. All of them must be valid (they can issue each other), or none
/// is stored. One that is there already stays as it is.
pub fn import_certificates(dirs: &UserDirs, chain: &[u8]) -> KResult {
    Trust::new(dirs, aes_keys::keys()).import_certificates(chain)
}
/// Signature and format. For a ticket that was issued to one console, `Ticket::fix_up_title_key` comes first.
pub fn verify_ticket(dirs: &UserDirs, ticket: &Ticket) -> KResult {
    Trust::new(dirs, aes_keys::keys()).verify_ticket(ticket)
}
/// Signature, format, and the hashes of the content records.
pub fn verify_metadata(dirs: &UserDirs, tmd: &TitleMetadata) -> KResult {
    Trust::new(dirs, aes_keys::keys()).verify_metadata(tmd)
}
/// `header` as it was received, `exheader` decrypted. Only a title with code needs that.
pub fn verify_ncch(header: &NcchHeader, exheader: Option<&ExHeader>) -> KResult {
    verify_ncch_with(aes_keys::keys(), header, exheader.map_or(&[], |exheader| &exheader.raw))
}

/// Certificates and keys.
pub(super) struct Trust<'a> {
    folder: PathBuf,
    keys: &'a Keys,
}
impl<'a> Trust<'a> {
    pub fn new(dirs: &UserDirs, keys: &'a Keys) -> Self {
        Self { folder: certificates_dir(dirs), keys }
    }

    pub fn import_certificates(&self, chain: &[u8]) -> KResult {
        let mut certificates = Vec::new();
        let mut rest = chain;
        while !rest.is_empty() {
            let (certificate, size) = Certificate::parse(rest).map_err(|_| {
                log::error!("Invalid certificate at offset {:#x}", chain.len() - rest.len());
                VERIFICATION_FAILED
            })?;
            certificates.push(certificate);
            rest = &rest[size..];
        }
        for certificate in &certificates {
            let name = certificate.full_name();
            if !is_valid_name(&name) || !self.verify_chain(certificate, &certificates) {
                log::error!("Certificate {name} does not verify");
                return Err(VERIFICATION_FAILED);
            }
        }
        for certificate in &certificates {
            let name = certificate.full_name();
            if self.load(&name).is_none()
                && let Err(error) = files::write_atomic(&self.path(&name), &certificate.to_bytes())
            {
                log::error!("Could not write certificate {name}: {error}");
            }
        }
        Ok(())
    }
    pub fn verify_ticket(&self, ticket: &Ticket) -> KResult {
        if ticket.signature_type != signature_type::RSA_2048_SHA256 {
            return Err(INVALID_SIGNATURE_TYPE);
        }
        if ticket.format_version != 1 {
            return Err(INVALID_TICKET_VERSION);
        }
        self.verify_data(&ticket.issuer, &["XS"], ticket.signature_type, &ticket.signature, &ticket.signed_data())
    }
    pub fn verify_metadata(&self, tmd: &TitleMetadata) -> KResult {
        if tmd.signature_type != signature_type::RSA_2048_SHA256 {
            return Err(INVALID_SIGNATURE_TYPE);
        }
        if tmd.format_version != 1 {
            return Err(INVALID_METADATA_VERSION);
        }
        self.verify_data(&tmd.issuer, &["CP", "SP"], tmd.signature_type, &tmd.signature, tmd.signed_data())?;
        if !tmd.hashes_match() {
            log::error!("TMD content record hashes do not match");
            return Err(VERIFICATION_FAILED);
        }
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.cert"))
    }
    fn load(&self, name: &str) -> Option<Certificate> {
        if !is_valid_name(name) {
            return None;
        }
        let (certificate, _) = Certificate::parse(&files::read(&self.path(name)).ok()?).ok()?;
        (certificate.full_name() == name).then_some(certificate)
    }
    /// Those that are being imported go first.
    fn find(&self, name: &str, pending: &[Certificate]) -> Option<Certificate> {
        let pending = pending.iter().find(|certificate| certificate.full_name() == name);
        pending.cloned().or_else(|| self.load(name))
    }

    fn is_issued_by_root(&self, certificate: &Certificate) -> bool {
        if certificate.issuer_text() != "Root" || !certificate.name_text().starts_with("CA") {
            return false;
        }
        let Some(root) = self.keys.rsa(RsaSlot::EsRoot) else {
            log::error!("The public key of the root is missing");
            return false;
        };
        certificate.signature_type == signature_type::RSA_4096_SHA256
            && root.verify(&certificate.signed_data(), &certificate.signature)
    }
    /// Up to the root.
    fn verify_chain(&self, certificate: &Certificate, pending: &[Certificate]) -> bool {
        // Certificates could issue each other in a circle.
        const MAX_LENGTH: usize = 8;
        let mut current = certificate.clone();
        for _ in 0..MAX_LENGTH {
            let issuer = current.issuer_text();
            if issuer == "Root" {
                return self.is_issued_by_root(&current);
            }
            match self.find(&issuer, pending) {
                Some(issuer) if current.verify_issued_by(&issuer) => current = issuer,
                _ => return false,
            }
        }
        false
    }
    /// The signer must be one of the kinds that may sign this, and its issuer one that the root has issued.
    fn verify_data(&self, issuer: &str, kinds: &[&str], signature_type: u32, signature: &[u8], data: &[u8]) -> KResult {
        let problem = |text: &str| {
            log::error!("{issuer}: {text}");
            VERIFICATION_FAILED
        };
        let signer = self.load(issuer).ok_or_else(|| problem("the certificate was not found"))?;
        let name = signer.name_text();
        if !kinds.iter().any(|kind| name.starts_with(kind)) {
            return Err(problem("the certificate cannot sign this"));
        }
        let ca = self.load(&signer.issuer_text());
        if !ca.is_some_and(|ca| self.is_issued_by_root(&ca) && signer.verify_issued_by(&ca)) {
            return Err(problem("the chain of the certificate is not valid"));
        }
        if !signer.verify_signature(signature_type, signature, data) {
            return Err(problem("the signature is not valid"));
        }
        Ok(())
    }
}

/// The name becomes that of a file.
fn is_valid_name(name: &str) -> bool {
    (1..=0x80).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// Data is signed with one key for all. A title with code has the key in its access descriptor, and that is signed with
/// one key for all.
pub(super) fn verify_ncch_with(keys: &Keys, header: &NcchHeader, exheader: &[u8]) -> KResult {
    const SIGNATURE: usize = 0x100;
    let verify = |what: &str, key: Option<&RsaKey>, signature: &[u8], data: &[u8]| {
        if key.is_some_and(|key| key.verify(data, signature)) {
            return Ok(());
        }
        log::error!("The signature of the {what} is not valid");
        Err(INVALID_NCCH)
    };
    if &header.magic != b"NCCH" {
        return Err(INVALID_NCCH);
    }
    let (signature, signed) = bytemuck::bytes_of(header).split_at(SIGNATURE);
    if header.is_data() && !header.is_executable() {
        return verify("CFA header", keys.rsa(RsaSlot::NcchCfa), signature, signed);
    }
    let descriptor = exheader.get(0x400..0x800).ok_or(INVALID_NCCH)?;
    let (descriptor_signature, descriptor) = descriptor.split_at(SIGNATURE);
    verify("access descriptor", keys.rsa(RsaSlot::AccessDescriptor), descriptor_signature, descriptor)?;
    let key = RsaKey { modulus: descriptor[..0x100].to_vec(), exponent: vec![1, 0, 1], private: None };
    verify("CXI header", Some(&key), signature, signed)
}
