// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: JSON web tokens that the web service signed for a room.

use std::time::SystemTime;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{SignatureVerificationAlgorithm, SubjectPublicKeyInfoDer, alg_id};
use serde_json::Value;

use crate::room::{UserData, VerifyUser};

pub struct Verifier {
    /// `RSAPublicKey` of PKCS #1. Without it no token is good.
    key: Option<Vec<u8>>,
}

impl Verifier {
    /// The key as PEM, `BEGIN PUBLIC KEY`.
    pub fn new(pem: &str) -> Self {
        let key = SubjectPublicKeyInfoDer::from_pem_slice(pem.as_bytes()).ok();
        Self { key: key.and_then(|key| rsa_key(&key).map(<[u8]>::to_vec)) }
    }

    fn user(&self, verify_uid: &str, token: &str) -> Result<UserData, &'static str> {
        let mut parts = token.split('.');
        let (Some(header), Some(claims), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("not a token");
        };
        let signed = &token[..header.len() + 1 + claims.len()];
        let json = |part| {
            let bytes = base64_url(part).ok_or("not base64")?;
            serde_json::from_slice::<Value>(&bytes).map_err(|_| "not JSON")
        };
        let (header, claims) = (json(header)?, json(claims)?);
        let is = |value: &Value, text: &str| value.as_str().is_some_and(|value| value.eq_ignore_ascii_case(text));
        if !is(&header["alg"], "RS256") {
            return Err("wrong algorithm");
        }
        if header.get("typ").is_some_and(|kind| !is(kind, "JWT")) {
            return Err("wrong type");
        }

        let key = self.key.as_ref().ok_or("no public key")?;
        let signature = base64_url(signature).ok_or("not base64")?;
        rs256().verify_signature(key, signed.as_bytes(), &signature).map_err(|_| "wrong signature")?;

        let now = SystemTime::UNIX_EPOCH.elapsed().map_or(0, |now| now.as_secs());
        let time = |claim: &str| claims.get(claim).map(|time| time.as_u64().ok_or("time is not a number")).transpose();
        if time("exp")?.is_some_and(|expires| now > expires) {
            return Err("expired");
        }
        if time("nbf")?.is_some_and(|begins| begins > now) {
            return Err("not valid yet");
        }
        if claims["iss"] != "citra-core" {
            return Err("wrong issuer");
        }
        if claims["aud"] != format!("external-{verify_uid}") {
            return Err("for another room");
        }
        if time("iat")?.is_none() || claims.get("jti").is_none() {
            return Err("no time or no ID");
        }

        let text = |claim: &str| claims[claim].as_str().unwrap_or_default().to_owned();
        Ok(UserData {
            username: text("username"),
            display_name: text("displayName"),
            avatar_url: text("avatarUrl"),
            moderator: claims["roles"].as_array().is_some_and(|roles| roles.iter().any(|role| role == "moderator")),
        })
    }
}

impl VerifyUser for Verifier {
    fn load(&mut self, verify_uid: &str, token: &str) -> UserData {
        self.user(verify_uid, token).unwrap_or_else(|error| {
            log::info!("Verification failed: {error}");
            UserData::default()
        })
    }
}

/// `ring` is a dependency of `rustls`, not one of ours. It takes keys of 2048 to 8192 bits.
fn rs256() -> &'static dyn SignatureVerificationAlgorithm {
    #[allow(deprecated)] // As in `http_config`.
    let provider = rustls::crypto::ring::default_provider();
    *provider
        .signature_verification_algorithms
        .all
        .iter()
        .find(|algorithm| {
            algorithm.signature_alg_id() == alg_id::RSA_PKCS1_SHA256
                && algorithm.public_key_alg_id() == alg_id::RSA_ENCRYPTION
        })
        .expect("rustls verifies RSA with SHA-256")
}

/// The key in a `SubjectPublicKeyInfo`, if it is one of RSA.
fn rsa_key(info: &[u8]) -> Option<&[u8]> {
    /// Splits off a value with this tag: what is in it, and what comes after it.
    fn value(tag: u8, der: &[u8]) -> Option<(&[u8], &[u8])> {
        let (&[found, length], rest) = der.split_first_chunk()?;
        let (length, rest) = match length {
            0..=0x7F => (usize::from(length), rest),
            0x81..=0x84 => {
                let (bytes, rest) = rest.split_at_checked(usize::from(length & 0x7F))?;
                (bytes.iter().fold(0, |length, byte| length << 8 | usize::from(*byte)), rest)
            }
            _ => return None,
        };
        (found == tag).then(|| rest.split_at_checked(length))?
    }
    const SEQUENCE: u8 = 0x30;
    const BIT_STRING: u8 = 0x03;
    let (info, _) = value(SEQUENCE, info)?;
    let (algorithm, info) = value(SEQUENCE, info)?;
    let (key, _) = value(BIT_STRING, info)?;
    // The first byte counts the unused bits of the last one.
    key.strip_prefix(&[0]).filter(|_| algorithm == alg_id::RSA_ENCRYPTION.as_ref())
}

/// Takes the letters of both alphabets. The C++ decodes claims with the plain one, and fails when a name in them needs a `-`
/// or `_`.
fn base64_url(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    for group in text.chunks(4) {
        let mut bits = 0u32;
        for &letter in group {
            let value = match letter {
                b'A'..=b'Z' => letter - b'A',
                b'a'..=b'z' => letter - b'a' + 26,
                b'0'..=b'9' => letter - b'0' + 52,
                b'-' | b'+' => 62,
                b'_' | b'/' => 63,
                _ => return None,
            };
            bits = bits << 6 | u32::from(value);
        }
        if group.len() == 1 {
            return None;
        }
        bits <<= 6 * (4 - group.len());
        bytes.extend_from_slice(&bits.to_be_bytes()[1..group.len()]);
    }
    Some(bytes)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    // Made with `openssl genrsa` and `openssl dgst -sha256 -sign`. The private key is gone.
    pub const KEY: &str = "\
-----BEGIN PUBLIC KEY-----\n\
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtFv17Gs6nKj6UfypprcY\n\
QgMSBvQuE+ExR64FyongzK/y16gvEDT98Q2Ei/88MFnWtaB7+rdyVp8WDWhERYmT\n\
4qL+vhKTpeeyQ6Ji77Apb4G5odj5gVY1CYABJkMnKL3DKOhaWoBr4u8wS1Fe9em9\n\
v3Dhng50E8UOEjtuSFKLcoE8wvxOME9WtMeHGIcwYyqKETmVuo6oTHX5xVBk1uJO\n\
eEcfWYBIpFbxyjH1Niqrz/DiJHNb/S0dZAKE3qG6AScVFoIBEHS1C2js/t/X8aQ6\n\
tHtjYT7WmsxKnhAyb32yRAtrTlKZCaMtG2mCmGsFeEdxVJrRFGrHVjaADi+UQ71s\n\
/wIDAQAB\n\
-----END PUBLIC KEY-----";
    pub const GOOD: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJjaXRyYS1jb3JlIiwiYXVkIjoiZXh0ZXJuYWwtcm9vbSIsImlhdCI\
         6MTcwMDAwMDAwMCwianRpIjoiMSIsInVzZXJuYW1lIjoibWltaSIsImRpc3BsYXlOYW1lIjoiTWltaSDDvz8-fiIsImF2YXRhclV\
         ybCI6Imh0dHBzOi8vYS5iL2MucG5nIiwicm9sZXMiOlsidXNlciIsIm1vZGVyYXRvciJdfQ.rq6EfMwFK6vSLmG962pvnTLh9Udf\
         NqiChqzCsknNi0bWZ1O5QQ8GjPLGE6Mb1lhBnps5yz-H4jX3ueWaPUAK6in9VxCpKHpP9EGBnXnRnMvPV4ya1rOs5EJry03IHlj8\
         R6iejBb7WZ_8rjChCBmIMOY80pKVl_KhnltBPgKvpf1a6jyae8rEHvM2rO9VAkksFUkrCx17d61GPPS-cPD8pdOvfoNrDiqL82m2\
         nN2vo2NJsc9jQRY-5gJPGrAGs4kt4vIAOJh1kGnRBDlJxhUtOWVIv98Fds1Ub8cSLU_xy-vlj4Im49FDv--GsSOTae2iK9K6jsBg\
         1Ko2TQ9ESgOGGw";
    const EXPIRED: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJjaXRyYS1jb3JlIiwiYXVkIjoiZXh0ZXJuYWwtcm9vbSIsImlhdCI\
         6MTcwMDAwMDAwMCwianRpIjoiMSIsInVzZXJuYW1lIjoibWltaSIsImRpc3BsYXlOYW1lIjoiTWltaSDDvz8-fiIsImF2YXRhclV\
         ybCI6Imh0dHBzOi8vYS5iL2MucG5nIiwicm9sZXMiOlsidXNlciIsIm1vZGVyYXRvciJdLCJleHAiOjE3MDAwMDAwMDF9.iPLNjh\
         ScxBjTwPdNEC2OqdzagYufD69OpdpbfUZRQD8Heq4J983epy3Bz-GP0zHdWKlxNiSO9CYUxBl8G7vzRvJ51rYTAiUYg7qMAIrVUg\
         eedUU0CGws6LKO5y7R21gstC1cb53bvbwTImp9aE30g9Qot35OyCQ4EcXuQIBipF2lyV_VxsdbrMOWdOdk7b_-EjAHAQj27Q9VNQ\
         Q_hXiDa0k4vE5H-aR0cqoEDgT4mGgKE483_5A6d8-229NqyjJTxbXprbdgqFCQIgV-LgoPzHcH1G2JUbhyN0aHfcK09s0MLMjMTm\
         ZXpYWzxyrpGu51sPXTOsFFwS6TUGF4UWzxBw";
    const NO_ID: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJjaXRyYS1jb3JlIiwiYXVkIjoiZXh0ZXJuYWwtcm9vbSIsImlhdCI\
         6MTcwMDAwMDAwMCwidXNlcm5hbWUiOiJtaW1pIiwiZGlzcGxheU5hbWUiOiJNaW1pIMO_Pz5-IiwiYXZhdGFyVXJsIjoiaHR0cHM\
         6Ly9hLmIvYy5wbmciLCJyb2xlcyI6WyJ1c2VyIiwibW9kZXJhdG9yIl19.QgP8gq6xXINpu9d7e-6DuOIL4f4SKEQqkF6YfTASyU\
         7en2-j0VyWPCDkoCnRCrB6eKnbFCTv6ctWWYyw36KpLz7M1DsvTIEzNQCYcmlSHCjhmcGrP0zqSlrc7gHn46ZdVXfLP2cNqgY55Q\
         MngX3A21kPSjJjNkCX22Pow_2ENcl_cbLaiJylnk0NJH321vFLdlQqMS00mLvmkOrJ28RyLp0bjBmyeX1eIrh6pBSgyapsbLLOOv\
         KvbMEDKuNDpeoc5EqlwQXnQM7G6qBdfRevqmgcQhvN3XK2LMICDNI4fpnPFExULTvcIPoO-ELHuNHozB8FQURDnV9JcDP1UfNyoQ";
    const ISSUER: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzb21lb25lIiwiYXVkIjoiZXh0ZXJuYWwtcm9vbSIsImlhdCI6MTc\
         wMDAwMDAwMCwianRpIjoiMSIsInVzZXJuYW1lIjoibWltaSIsImRpc3BsYXlOYW1lIjoiTWltaSDDvz8-fiIsImF2YXRhclVybCI\
         6Imh0dHBzOi8vYS5iL2MucG5nIiwicm9sZXMiOlsidXNlciIsIm1vZGVyYXRvciJdfQ.ZeYgibes2KkJdjI0BesSJfSJAg3st2Eh\
         Uo_dauFeECk_H0UaIN445bU59MRG1h--Bh5AJ_iv7cK4fp5P96PXuQdf3wbYX4SyM44maNlkgmjesy-hcbjqd3o8hsYpdCdLMVPG\
         BlkE0by7F9OB-hlSUSNAblO_RvHHGCHrmeE1oI1d4hWWfeg3MKFGw2MYbl888hPLbOp8AZCNk1epkZZoF-NJphE4ox_RT_N5Oewp\
         jKnrCjTWiK-kEHIRzLahLr6xXFPwph5oCjMoEIv-mgdgUSPBzaOQHQyX_W5S7WERnSusmZHkXMChMBCPPvGD2e5xMEjyPkcL6rN6\
         JDZ2IhHuGg";
    const PLAIN: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJjaXRyYS1jb3JlIiwiYXVkIjoiZXh0ZXJuYWwtcm9vbSIsImlhdCI\
         6MTcwMDAwMDAwMCwianRpIjoiMSJ9.ENiR106joeL9rhpfPWW5W3rOda_HHUqsAzJbPP2ZUcdHZ97RQygiUmKjkK6X48VYsuM7xG\
         Dh6JzyxVwZiVANPQ9rP2U8GDQ7uoV1kHODttdsiooyMd3Sg_yXqM0eXHrS2AflDumxyxph8ZqrfmY0JXTEgn_ewLc8rcG3ZMI35X\
         -Q_xN7zm66D_3X4QLdZdq_5OBU_zPHVIIFrORX-jRYGFuEi0SzHF79p750GXigUG8k8NIVuoTB-TTOdUlPTSxdCL1ASbQezAVoWG\
         IsD-5y_F97S_hYzDZ6GjUKQ4tyC-yUWFYnbaRFtfvLW0oDYX_S73FpNH-X8F1ilryRG-ZxCA";

    #[test]
    fn a_good_token_says_who_it_is() {
        let mut verifier = Verifier::new(KEY);
        let user = UserData {
            username: "mimi".into(),
            // In base64 this needs a letter that the plain alphabet does not have.
            display_name: "Mimi ÿ?>~".into(),
            avatar_url: "https://a.b/c.png".into(),
            moderator: true,
        };
        assert_eq!(verifier.load("room", GOOD), user);
        assert_eq!(verifier.user("room", PLAIN), Ok(UserData::default()));
        assert_eq!(verifier.load("other", GOOD), UserData::default());
    }

    #[test]
    fn a_bad_token_says_nothing() {
        let verifier = Verifier::new(KEY);
        assert_eq!(verifier.user("room", EXPIRED), Err("expired"));
        assert_eq!(verifier.user("room", NO_ID), Err("no time or no ID"));
        assert_eq!(verifier.user("room", ISSUER), Err("wrong issuer"));
        assert_eq!(verifier.user("other", GOOD), Err("for another room"));

        // The claims of one with the signature of the other.
        let (claims, _) = GOOD.rsplit_once('.').unwrap();
        let (_, signature) = PLAIN.rsplit_once('.').unwrap();
        assert_eq!(verifier.user("room", &format!("{claims}.{signature}")), Err("wrong signature"));
        // {"alg":"none"} and {"alg":"HS256"}
        for header in ["eyJhbGciOiJub25lIn0", "eyJhbGciOiJIUzI1NiJ9"] {
            let (_, rest) = GOOD.split_once('.').unwrap();
            assert_eq!(verifier.user("room", &format!("{header}.{rest}")), Err("wrong algorithm"));
        }
        for text in ["", ".", "..", "a.b.c", "é.é.é", &format!("{GOOD}.")] {
            assert!(verifier.user("room", text).is_err(), "{text}");
        }
        for key in ["", "no key", &KEY.replace("MIIB", "MIIC"), &KEY.replace("PUBLIC", "RSA PUBLIC")] {
            assert!(Verifier::new(key).user("room", GOOD).is_err());
        }
    }

    #[test]
    fn base64() {
        for (text, bytes) in [("", &b""[..]), ("Zg", b"f"), ("Zg==", b"f"), ("Zm8", b"fo"), ("Zm9vYg", b"foob")] {
            assert_eq!(base64_url(text).unwrap(), bytes);
        }
        assert_eq!(base64_url("-_+/"), Some(vec![0xFB, 0xFF, 0xBF]));
        assert_eq!(base64_url("Zm9vY"), None);
        assert_eq!(base64_url("Zm 8"), None);
    }
}
