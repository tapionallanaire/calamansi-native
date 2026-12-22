// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! RSA with the public keys in the user's key file.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RsaKey {
    pub modulus: Vec<u8>,
    pub exponent: Vec<u8>,
    pub private: Option<Vec<u8>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RsaSlot {
    Numbered(u8),
    TicketWrap,
    SecureInfo,
    LocalFriendCodeSeed,
    EsRoot,
    AccessDescriptor,
    NcchCfa,
}
/// `None` if the user's files do not have it.
pub fn slot(which: RsaSlot) -> Option<&'static RsaKey> {
    todo!("core-root-hw-crypto")
}
impl RsaKey {
    pub fn power(&self, message: &[u8], out_len: usize) -> Vec<u8> {
        todo!("core-root-hw-crypto")
    }
    /// PKCS#1 v1.5 with SHA-256.
    pub fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        todo!("core-root-hw-crypto")
    }
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        todo!("core-root-hw-crypto")
    }
}
