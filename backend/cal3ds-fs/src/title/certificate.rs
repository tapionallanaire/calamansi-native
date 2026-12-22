// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-title-formats`: CIA container, ticket, TMD, certificates, OTP and seed database.
//!
//! Certificates: a public key with a name, signed by the one before it in the chain.

use super::{field, put, signature_type, split_signature, text};
use crate::rsa::RsaKey;
use crate::{LoadError, LoadResult, ecc};

/// `Certificate::PublicKeyType`.
pub mod public_key_type {
    pub const RSA_4096: u32 = 0;
    pub const RSA_2048: u32 = 1;
    pub const ECC: u32 = 2;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    pub signature_type: u32,
    pub signature: Vec<u8>,
    pub issuer: [u8; 0x40],
    pub key_type: u32,
    pub name: [u8; 0x40],
    pub expiration: u32,
    /// Modulus and exponent, or both coordinates of the point.
    pub public_key: Vec<u8>,
    private_key: Option<ecc::PrivateKey>,
    /// The signed part as it was read. Empty for a certificate that was made here.
    signed: Vec<u8>,
}

/// In front of the public key.
const BODY_SIZE: usize = 0x88;
const RSA_4096_SIZE: usize = 0x200;
const RSA_2048_SIZE: usize = 0x100;
const EXPONENT_SIZE: usize = 4;
const POINT_SIZE: usize = 2 * ecc::INT_SIZE;

impl Certificate {
    /// With the bytes it took.
    pub fn parse(data: &[u8]) -> LoadResult<(Self, usize)> {
        let (signature_type, signature, signed) = split_signature(data)?;
        let body = signed.get(..BODY_SIZE).ok_or(LoadError::Error)?;
        let key_type = u32::from_be_bytes(field(body, 0x40));
        let (key_size, padding) = match key_type {
            public_key_type::RSA_4096 => (RSA_4096_SIZE + EXPONENT_SIZE, 0x34),
            public_key_type::RSA_2048 => (RSA_2048_SIZE + EXPONENT_SIZE, 0x34),
            public_key_type::ECC => (POINT_SIZE, 0x3C),
            _ => return Err(LoadError::Error),
        };
        let size = BODY_SIZE + key_size + padding;
        let whole = signed.get(..size).ok_or(LoadError::Error)?;
        let certificate = Self {
            signature_type,
            signature,
            issuer: field(body, 0),
            key_type,
            name: field(body, 0x44),
            expiration: u32::from_be_bytes(field(body, 0x84)),
            public_key: whole[BODY_SIZE..][..key_size].to_vec(),
            private_key: None,
            signed: whole.to_vec(),
        };
        Ok((certificate, data.len() - signed.len() + size))
    }
    /// The signature with its type is padded to 0x40 bytes (0x80 for ECDSA), and the signed part behind it to a multiple
    /// of 0x40 above its size.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.signature_type == 0 {
            return Vec::new();
        }
        let mut out = self.signature_type.to_be_bytes().to_vec();
        out.extend_from_slice(&self.signature);
        pad(&mut out);
        out.extend(self.body());
        out
    }
    fn body(&self) -> Vec<u8> {
        let mut out = vec![0; BODY_SIZE];
        put(&mut out, 0, &self.issuer);
        put(&mut out, 0x40, &self.key_type.to_be_bytes());
        put(&mut out, 0x44, &self.name);
        put(&mut out, 0x84, &self.expiration.to_be_bytes());
        out.extend_from_slice(&self.public_key);
        pad(&mut out);
        out
    }
    /// As it was read. Changes to the fields do not show here.
    pub fn signed_data(&self) -> Vec<u8> {
        if self.signed.is_empty() { self.body() } else { self.signed.clone() }
    }

    pub fn issuer_text(&self) -> String {
        text(&self.issuer)
    }
    pub fn name_text(&self) -> String {
        text(&self.name)
    }
    /// The issuer of what this certificate signs.
    pub fn full_name(&self) -> String {
        format!("{}-{}", self.issuer_text(), self.name_text())
    }

    pub fn verify_issued_by(&self, issuer: &Certificate) -> bool {
        issuer.verify_signature(self.signature_type, &self.signature, &self.signed_data())
    }
    /// Takes only the signature type with SHA-256 that goes with the key.
    pub fn verify_signature(&self, signature_type: u32, signature: &[u8], data: &[u8]) -> bool {
        let (expected_type, modulus_size) = match self.key_type {
            public_key_type::RSA_4096 => (signature_type::RSA_4096_SHA256, RSA_4096_SIZE),
            public_key_type::RSA_2048 => (signature_type::RSA_2048_SHA256, RSA_2048_SIZE),
            public_key_type::ECC => {
                return signature_type == signature_type::ECDSA_SHA256
                    && signature.try_into().is_ok_and(|rs| self.verify(data, &ecc::Signature::from_bytes(rs)));
            }
            _ => return false,
        };
        if signature_type != expected_type
            || signature.len() != modulus_size
            || self.public_key.len() != modulus_size + EXPONENT_SIZE
        {
            return false;
        }
        let (modulus, exponent) = self.public_key.split_at(modulus_size);
        RsaKey { modulus: modulus.to_vec(), exponent: exponent.to_vec(), private: None }.verify(data, signature)
    }
    /// For elliptic keys only.
    pub fn verify(&self, data: &[u8], signature: &ecc::Signature) -> bool {
        self.ecc_public_key().is_some_and(|key| key.verify(data, signature))
    }
    pub fn ecc_public_key(&self) -> Option<ecc::PublicKey> {
        if self.key_type != public_key_type::ECC {
            log::error!("Certificate is not ECC");
            return None;
        }
        Some(ecc::PublicKey::from_bytes(self.public_key.as_slice().try_into().ok()?))
    }
    pub fn sign(&self, data: &[u8]) -> Option<ecc::Signature> {
        Some(self.ecc_private_key()?.sign(data))
    }
    pub fn agree(&self, other: &ecc::PublicKey) -> Option<Vec<u8>> {
        Some(self.ecc_private_key()?.agree(other))
    }
    fn ecc_private_key(&self) -> Option<&ecc::PrivateKey> {
        if self.private_key.is_none() {
            log::error!("Certificate has no private ECC key");
        }
        self.private_key.as_ref()
    }

    /// A child certificate with a new key, signed by `parent`.
    pub fn issue_ecc(parent: &Certificate, issuer: [u8; 0x40], name: [u8; 0x40], expiration: u32) -> Option<Self> {
        let unsigned = ecc::Signature::from_bytes(&[0; POINT_SIZE]);
        let mut child = Self::from_private_key(issuer, name, expiration, ecc::PrivateKey::generate(), unsigned);
        child.signature = parent.sign(&child.body())?.to_bytes().to_vec();
        if !child.verify_issued_by(parent) {
            log::error!("Failed to verify newly generated certificate");
        }
        Some(child)
    }
    pub fn from_private_key(
        issuer: [u8; 0x40],
        name: [u8; 0x40],
        expiration: u32,
        key: ecc::PrivateKey,
        signature: ecc::Signature,
    ) -> Self {
        Self {
            signature_type: signature_type::ECDSA_SHA256,
            signature: signature.to_bytes().to_vec(),
            issuer,
            key_type: public_key_type::ECC,
            name,
            expiration,
            public_key: key.public().to_bytes().to_vec(),
            private_key: Some(key),
            signed: Vec::new(),
        }
    }
}

/// With at least one zero.
fn pad(out: &mut Vec<u8>) {
    out.resize((out.len() + 1).next_multiple_of(super::SECTION_ALIGNMENT), 0);
}
