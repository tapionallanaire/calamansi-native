// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! ECDSA and ECDH on sect233r1.

pub type Scalar = [u8; 0x1E];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivateKey(pub Scalar);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pub x: Scalar,
    pub y: Scalar,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature {
    pub r: Scalar,
    pub s: Scalar,
}

impl PrivateKey {
    pub fn generate() -> Self {
        todo!("core-root-hw-crypto")
    }
    /// `fix_up` reduces a key that is larger than the order, as the console's own code does.
    pub fn new(x: &[u8], fix_up: bool) -> Self {
        todo!("core-root-hw-crypto")
    }
    pub fn public(&self) -> PublicKey {
        todo!("core-root-hw-crypto")
    }
    /// Over the SHA-256 of `data`.
    pub fn sign(&self, data: &[u8]) -> Signature {
        todo!("core-root-hw-crypto")
    }
    pub fn agree(&self, other: &PublicKey) -> Vec<u8> {
        todo!("core-root-hw-crypto")
    }
}
impl PublicKey {
    pub fn verify(&self, data: &[u8], signature: &Signature) -> bool {
        todo!("core-root-hw-crypto")
    }
}
/// From the user's key file.
pub fn root_public_key() -> Option<PublicKey> {
    todo!("core-root-hw-crypto")
}
