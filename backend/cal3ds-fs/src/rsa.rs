// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! RSA with the public keys in the user's key file.

use crate::aes_keys;
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Clone, Default, PartialEq, Eq)]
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
    aes_keys::keys().rsa(which)
}

pub(crate) enum Part {
    Exponent,
    Modulus,
    Private,
}
impl RsaSlot {
    const NUMBERED: u8 = 4;

    /// What a line of the section `:RSA` sets.
    pub(crate) fn parse_name(name: &str) -> Option<(Self, Part)> {
        if let Some(rest) = name.strip_prefix("slot0x") {
            let (number, part) = if let Some(number) = rest.strip_suffix('X') {
                (number, Part::Exponent)
            } else if let Some(number) = rest.strip_suffix('M') {
                (number, Part::Modulus)
            } else {
                (rest.strip_suffix('P')?, Part::Private)
            };
            let number = u8::from_str_radix(number, 16).ok().filter(|number| *number < Self::NUMBERED)?;
            return Some((Self::Numbered(number), part));
        }
        let (name, part) = match name.strip_suffix("Exp") {
            Some(name) => (name, Part::Exponent),
            None => (name.strip_suffix("Mod")?, Part::Modulus),
        };
        let slot = match name {
            "ticketWrap" => Self::TicketWrap,
            "secureInfo" => Self::SecureInfo,
            "lfcs" => Self::LocalFriendCodeSeed,
            "esRoot" => Self::EsRoot,
            "accessDesc" => Self::AccessDescriptor,
            "ncchCfa" => Self::NcchCfa,
            _ => return None,
        };
        Some((slot, part))
    }
}

impl RsaKey {
    /// `message` to the public exponent. As in Crypto++, a result longer than `out_len` loses its high bytes.
    pub fn power(&self, message: &[u8], out_len: usize) -> Vec<u8> {
        low_bytes(&self.raise(message, &self.exponent), out_len)
    }
    /// PKCS#1 v1.5 with SHA-256. `None` without a private exponent or if it does not belong to the public key.
    pub fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        let Some(private) = self.private.as_deref().filter(|private| !private.is_empty()) else {
            log::error!("Cannot sign, RSA slot does not have a private key");
            return None;
        };
        let len = self.checked_len()?;
        let encoded = encode_message(message, len)?;
        let signature = low_bytes(&self.raise(&encoded, private), len);
        (self.power(&signature, len) == encoded).then_some(signature)
    }
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Some(encoded) = self.checked_len().and_then(|len| encode_message(message, len)) else {
            log::error!("RSA verification failed: the key is not valid");
            return false;
        };
        self.power(signature, encoded.len()) == encoded
    }

    fn raise(&self, message: &[u8], exponent: &[u8]) -> BigUint {
        let modulus = BigUint::from_bytes_be(&self.modulus);
        if modulus == BigUint::ZERO {
            return modulus;
        }
        BigUint::from_bytes_be(message).modpow(&BigUint::from_bytes_be(exponent), &modulus)
    }
    /// Bytes of the modulus. `None` for keys that Crypto++ refuses (`RSAFunction::Validate`): an exponent of 1
    /// would make every message its own signature.
    fn checked_len(&self) -> Option<usize> {
        let (modulus, exponent) = (BigUint::from_bytes_be(&self.modulus), BigUint::from_bytes_be(&self.exponent));
        let one = BigUint::from(1u8);
        (modulus.bit(0) && exponent.bit(0) && exponent > one && exponent < modulus)
            .then(|| modulus.bits().div_ceil(8) as usize)
    }
}

/// EMSA-PKCS1-v1_5. `None` if the key is too short for it.
fn encode_message(message: &[u8], len: usize) -> Option<Vec<u8>> {
    const SHA256_ID: [u8; 19] =
        [0x30, 0x31, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0, 0x04, 0x20];
    let padding = len.checked_sub(3 + SHA256_ID.len() + 32).filter(|padding| *padding >= 8)?;
    let mut out = vec![0, 1];
    out.resize(2 + padding, 0xFF);
    out.push(0);
    out.extend(SHA256_ID);
    out.extend(Sha256::digest(message));
    Some(out)
}

/// The low `len` bytes, big endian (`Integer::Encode`).
pub(crate) fn low_bytes(value: &BigUint, len: usize) -> Vec<u8> {
    let mut out = value.to_bytes_le();
    out.resize(len, 0);
    out.reverse();
    out
}

/// Without the private exponent.
impl fmt::Debug for RsaKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RsaKey")
            .field("bits", &(self.modulus.len() * 8))
            .field("has_private", &self.private.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::aes_keys::from_hex;

    /// A key made for the tests with Crypto++; it protects nothing.
    pub(crate) fn test_key() -> RsaKey {
        RsaKey {
            modulus: from_hex(
                "9525e55e0a56184a41a3e245b6d2dc39284df2b1c3aef9987f149b3a3e723fab4e332932c8056c7563544f2744a19a82a4ccf9b52b\
                 c503f872fa88846dc9fa894df0916ef9e19c03244536ee9352befa4d837b4f7c0a0a7d400aa08b79178d8b309e8e6458aab9af6b5f\
                 54cd35b3d4091b999db380487247ce3f5c3e93166f95",
            )
            .unwrap(),
            exponent: vec![0x11],
            private: from_hex(
                "277af8f33ef8ac13a7f6acd637ec8596a8c956d4b3cc6f3ef47665532ea5c58f3a58d63316d4425b4effba99740ca8e658ccd8aff4\
                 ff71fe0051605f4a3cfe8d5a5b39107beae7fc5298f2db4912c65a8df2da686d94f914cfdf7d37d237678139974770ab1ec1e2c409\
                 dc983bf8049dd3138f4c9d3fb5ce0d9f75cad7bbf667",
            ),
        }
    }
    fn message() -> Vec<u8> {
        (0..100u32).map(|i| (i * 13 + 7) as u8).collect()
    }

    #[test]
    fn signature_is_the_one_of_cryptopp() {
        let expected = from_hex(
            "93ee126246629d4ad7f78a92c2e0354841a336db53ba4e448fc3fe421156382344bf77a791762adfe6d16744073c7ecb9cde5df479cd18\
             60717a15902139c28fc7e268fab90a27cc89a775b6702bc02c8a4949d55b07402ac691d9cfaa05a2cc9a377d11524b1f607822cf4573f0\
             6869f3268a2537278f050674ceb5cba792c2",
        )
        .unwrap();
        let key = test_key();
        assert_eq!(key.sign(&message()).unwrap(), expected);
        assert!(key.verify(&message(), &expected));
        assert!(!key.verify(b"another message", &expected));
        let mut bad = expected.clone();
        bad[127] ^= 1;
        assert!(!key.verify(&message(), &bad));
        assert!(!key.verify(&message(), &[]));
    }

    #[test]
    fn power_has_the_length_that_was_asked_for() {
        let full = from_hex(
            "179791136cbad68f60c15709cf3d9ae09148cce63e5ad92c8bceb613b62ab3909296d2fa43e016ce0cde43d01d3e714000dea5d2475d3b\
             9555aa1dcf094e2b3cc23b6bb689b2312d02dc5f40bb41f3d0c38e3d41e4644735ae256e29eaac2801dd1b85585bf1ce9c117b8a31904f\
             069fd43c2d1efad6c7f273c4e177873761a6",
        )
        .unwrap();
        let input: Vec<u8> = (1..=40).collect();
        let key = test_key();
        assert_eq!(key.power(&input, 128), full);
        assert_eq!(key.power(&input, 16), full[112..]);
        assert_eq!(key.power(&input, 140), [vec![0; 12], full].concat());
        assert_eq!(RsaKey::default().power(&input, 4), [0; 4]);
    }

    #[test]
    fn keys_that_prove_nothing_are_refused() {
        let good = test_key();
        // With the exponent 1, the encoded message is its own signature.
        let trivial = RsaKey { exponent: vec![1], ..good.clone() };
        assert!(!trivial.verify(&message(), &encode_message(&message(), 128).unwrap()));
        let short = RsaKey { modulus: good.modulus[..61].to_vec(), ..good.clone() };
        assert!(!short.verify(&message(), &[1]));
        assert!(!RsaKey::default().verify(&message(), &[0]));

        assert_eq!(RsaKey { private: None, ..good.clone() }.sign(&message()), None);
        assert_eq!(RsaKey { private: Some(vec![3]), ..good }.sign(&message()), None);
    }

    #[test]
    fn debug_output_has_no_private_part() {
        assert_eq!(format!("{:?}", test_key()), "RsaKey { bits: 1024, has_private: true, .. }");
    }
}
