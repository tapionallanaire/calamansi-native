// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! AES key slots, the key scrambler and CCM. Keys come only from `keys.txt` in the folder for system data of
//! the user. `default_keys.h` of the C++ carries console keys; none of it is ported.
//!
//! The file has the sections `:AES`, `:RSA` and `:ECC` with lines `name=hex`. `#` starts a comment, and lines
//! before the first section do not count. [`Keys`] has the keys of all three.

use crate::ecc;
use crate::rsa::{Part, RsaKey, RsaSlot};
use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, StreamCipherSeek};
use cal3ds_common::files::{UserDirs, UserPath};
use std::collections::HashMap;
use std::fmt;
use std::sync::{LazyLock, OnceLock};

pub type Key = [u8; 16];
pub type Iv = [u8; 16];

/// Key slots by use.
pub mod slot {
    pub const SSL: usize = 0x0D;
    pub const NCCH_SECURE3: usize = 0x18;
    pub const NCCH_SECURE4: usize = 0x1B;
    pub const NCCH_SECURE2: usize = 0x25;
    pub const NCCH_SECURE1: usize = 0x2C;
    pub const UDS_DATA: usize = 0x2D;
    pub const CECD_DATA: usize = 0x2E;
    pub const APT_WRAP: usize = 0x31;
    pub const FRD: usize = 0x36;
    pub const BOSS_DATA: usize = 0x38;
    pub const DLP_NFC_DATA: usize = 0x39;
    pub const TICKET_COMMON: usize = 0x3D;
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct NfcSecret {
    pub phrase: Vec<u8>,
    pub seed: Vec<u8>,
    pub hmac_key: Vec<u8>,
}

/// Without the values.
impl fmt::Debug for NfcSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NfcSecret(..)")
    }
}

/// Below the folder for system data.
pub const KEYS_FILE: &str = "keys.txt";
const SLOTS: usize = 0x40;
/// Has the key X of the two keys for `movable.sed`.
const MOVABLE_SLOT: usize = 0x35;

/// All keys that were found. Read once; every user holds the same.
///
/// The C++ selects a key Y for the slots 0x3D and 0x39 and reads the normal key afterwards. Here
/// [`common`](Self::common) and [`dlp_nfc`](Self::dlp_nfc) do both in one step, and nobody can see the choice of another.
#[derive(Default)]
pub struct Keys {
    slots: Vec<KeySlot>,
    /// Of the key scrambler. The hardware does not give it away; it was calculated from a normal key that a
    /// Wii U shares with the 3DS.
    generator: Option<Key>,
    common_y: [Option<Key>; 6],
    dlp_y: Option<Key>,
    nfc_y: Option<Key>,
    nfc_secrets: [NfcSecret; 2],
    nfc_iv: Option<Iv>,
    otp_key: Option<Key>,
    otp_iv: Option<Iv>,
    movable_y: Option<Key>,
    movable_cmac_y: Option<Key>,
    dlp_checksum_iv: Option<Iv>,
    rsa: HashMap<RsaSlot, RsaKey>,
    ecc_root: Option<ecc::PublicKey>,
}
#[derive(Clone, Copy, Default)]
struct KeySlot {
    x: Option<Key>,
    y: Option<Key>,
    /// Given as such. A key X or Y that comes later replaces it.
    normal: Option<Key>,
}

impl Keys {
    pub fn load(dirs: &UserDirs) -> Self {
        let path = dirs.get(UserPath::SysData).join(KEYS_FILE);
        match std::fs::read(&path) {
            Ok(text) => Self::parse(&String::from_utf8_lossy(&text)),
            Err(error) => {
                log::warn!("No console keys: {}: {error}", path.display());
                Self::default()
            }
        }
    }

    /// The text of a key file. A line that is not understood is logged without its value and left out.
    ///
    /// The C++ ignores six RSA keys of this file (`esRoot`, `accessDesc`, `ncchCfa`), so that nobody replaces the
    /// ones built into it. Nothing is built in here: the file is the only place they can come from.
    pub fn parse(text: &str) -> Self {
        let mut keys = Self { slots: vec![KeySlot::default(); SLOTS], ..Self::default() };
        let mut section = "";
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix(':') {
                section = name;
                continue;
            }
            if !matches!(section, "AES" | "RSA" | "ECC") {
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                log::error!("Key file: a line of :{section} has no value");
                continue;
            };
            // As in the C++, what follows the 32 digits of an AES key does not count. The other values take all of it.
            let digits = if section == "AES" && !name.starts_with("nfcSecret") { value.get(..32) } else { None };
            let Some(value) = from_hex(digits.unwrap_or(value.trim_ascii_end())) else {
                log::error!("Key file: the value of {name} is not hexadecimal");
                continue;
            };
            let known = match section {
                "AES" => keys.set_aes(name, value),
                "RSA" => keys.set_rsa(name, value),
                _ => keys.set_ecc(name, &value),
            };
            if known.is_none() {
                log::error!("Key file: {name} of :{section} is unknown or too short");
            }
        }
        if keys.generator.is_none() && keys.slots.iter().any(|slot| slot.x.is_some()) {
            log::warn!("Key file: without generatorConstant only the normal keys can be used");
        }
        keys
    }

    fn set_aes(&mut self, name: &str, value: Vec<u8>) -> Option<()> {
        if let Some(rest) = name.strip_prefix("nfcSecret") {
            let digits = rest.find(|c: char| !c.is_ascii_digit())?;
            let secret = self.nfc_secrets.get_mut(rest[..digits].parse::<usize>().ok()?)?;
            *match &rest[digits..] {
                "Phrase" => &mut secret.phrase,
                "Seed" => &mut secret.seed,
                "HmacKey" => &mut secret.hmac_key,
                _ => return None,
            } = value;
            return Some(());
        }

        let key = *value.first_chunk::<16>()?;
        if let Some(index) = name.strip_prefix("common") {
            *self.common_y.get_mut(index.parse::<usize>().ok()?)? = Some(key);
            return Some(());
        }
        if let Some(rest) = name.strip_prefix("slot0x") {
            let (number, kind) = rest.split_once("Key")?;
            let slot = self.slots.get_mut(usize::from_str_radix(number, 16).ok()?)?;
            *slot = match kind {
                "X" => KeySlot { x: Some(key), normal: None, ..*slot },
                "Y" => KeySlot { y: Some(key), normal: None, ..*slot },
                "N" => KeySlot { normal: Some(key), ..*slot },
                _ => return None,
            };
            return Some(());
        }
        *match name {
            "generatorConstant" => &mut self.generator,
            "otpKey" => &mut self.otp_key,
            "otpIV" => &mut self.otp_iv,
            "movableKeyY" => &mut self.movable_y,
            "movableCmacY" => &mut self.movable_cmac_y,
            "dlpKeyY" => &mut self.dlp_y,
            "nfcKeyY" => &mut self.nfc_y,
            "nfcIv" => &mut self.nfc_iv,
            "dlpChecksumModIv" => &mut self.dlp_checksum_iv,
            _ => return None,
        } = Some(key);
        Some(())
    }
    fn set_rsa(&mut self, name: &str, value: Vec<u8>) -> Option<()> {
        let (slot, part) = RsaSlot::parse_name(name)?;
        let key = self.rsa.entry(slot).or_default();
        match part {
            Part::Exponent => key.exponent = value,
            Part::Modulus => key.modulus = value,
            Part::Private => key.private = Some(value),
        }
        Some(())
    }
    fn set_ecc(&mut self, name: &str, value: &[u8]) -> Option<()> {
        let point = value.first_chunk().filter(|_| name == "rootPublicXY")?;
        self.ecc_root = Some(ecc::PublicKey::from_bytes(point));
        Some(())
    }

    /// For slots that are filled by the key file alone. See [`common`](Self::common) and
    /// [`dlp_nfc`](Self::dlp_nfc) for the slots 0x3D and 0x39.
    pub fn normal(&self, slot: usize) -> Option<Key> {
        let slot = self.slots.get(slot)?;
        slot.normal.or_else(|| self.scramble(&slot.x?, &slot.y?))
    }
    pub fn has_x(&self, slot: usize) -> bool {
        self.x(slot).is_some()
    }
    /// The scrambler with the slot's X and this Y.
    pub fn with_y(&self, slot: usize, y: &Key) -> Option<Key> {
        self.scramble(&self.x(slot)?, y)
    }
    pub fn common(&self, index: u8) -> Option<Key> {
        self.with_y(slot::TICKET_COMMON, self.common_y.get(usize::from(index))?.as_ref()?)
    }
    /// The slot 0x39 with the DLP or the NFC key Y.
    pub fn dlp_nfc(&self, nfc: bool) -> Option<Key> {
        self.with_y(slot::DLP_NFC_DATA, if nfc { &self.nfc_y } else { &self.dlp_y }.as_ref()?)
    }
    /// `None` as well if another key for amiibo is missing (`NfcSecretsAvailable`): one alone is of no use.
    pub fn nfc_secret(&self, locked: bool) -> Option<&NfcSecret> {
        let complete = |s: &NfcSecret| !s.phrase.is_empty() && !s.seed.is_empty() && !s.hmac_key.is_empty();
        (self.nfc_secrets.iter().all(complete) && self.dlp_nfc(true).is_some())
            .then(|| &self.nfc_secrets[usize::from(locked)])
    }
    pub fn nfc_iv(&self) -> Option<Iv> {
        self.nfc_iv
    }
    pub fn otp(&self) -> Option<(Key, Iv)> {
        let present = |key: Option<Key>| key.filter(|key| *key != [0; 16]);
        Some((present(self.otp_key)?, present(self.otp_iv)?))
    }
    pub fn movable(&self, cmac: bool) -> Option<Key> {
        self.with_y(MOVABLE_SLOT, if cmac { &self.movable_cmac_y } else { &self.movable_y }.as_ref()?)
    }
    /// The MAC address is xored into it.
    pub fn dlp_checksum_iv(&self) -> Option<Iv> {
        self.dlp_checksum_iv
    }
    /// `None` without the modulus or the exponent.
    pub fn rsa(&self, which: RsaSlot) -> Option<&RsaKey> {
        self.rsa.get(&which).filter(|key| !key.modulus.is_empty() && !key.exponent.is_empty())
    }
    pub fn root_public_key(&self) -> Option<ecc::PublicKey> {
        self.ecc_root
    }

    fn x(&self, slot: usize) -> Option<Key> {
        self.slots.get(slot)?.x
    }
    /// `None` without the constant. The C++ goes on with zero then and gets a key that decrypts to garbage.
    fn scramble(&self, x: &Key, y: &Key) -> Option<Key> {
        let [x, y, constant] = [x, y, self.generator.as_ref()?].map(|key| u128::from_be_bytes(*key));
        Some(((x.rotate_left(2) ^ y).wrapping_add(constant)).rotate_left(87).to_be_bytes())
    }
}

/// `None` if there is something else than digits. A single digit at the end does not count.
pub(crate) fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| char::from(c).to_digit(16);
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    pairs.iter().map(|[high, low]| Some((digit(*high)? << 4 | digit(*low)?) as u8)).collect()
}

/// The user's keys, for code that gets no [`Keys`] handed in. Empty until [`init_keys`] has run.
pub fn keys() -> &'static Keys {
    static NONE: LazyLock<Keys> = LazyLock::new(Keys::default);
    KEYS.get().unwrap_or_else(|| &NONE)
}
/// Reads the file the first time only.
pub fn init_keys(dirs: &UserDirs) {
    KEYS.get_or_init(|| Keys::load(dirs));
}
static KEYS: OnceLock<Keys> = OnceLock::new();

/// The CTR counter after `blocks` blocks. As in the C++ (`Add128` with 64 bits), nothing is carried into the upper half.
pub fn advance_counter(iv: &Iv, blocks: u64) -> Iv {
    let counter = u128::from_be_bytes(*iv);
    (counter >> 64 << 64 | u128::from((counter as u64).wrapping_add(blocks))).to_be_bytes()
}

pub const CCM_MAC_SIZE: usize = 16;
/// The nonce leaves three bytes for the length.
const CCM_MAX_LEN: usize = 0xFF_FFFF;

/// AES-CCM as `ps:PS` and `apt` use it: 12-byte nonce, 16-byte MAC at the end.
///
/// The 3DS puts the length rounded up to whole blocks into the first block of the MAC, so the `ccm` crate gives
/// another MAC. Data over 16 MiB comes back as zeros, as in the C++. Without a key the C++ encrypts with zeros.
pub fn ccm_encrypt(key: &Key, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    out.resize(data.len() + CCM_MAC_SIZE, 0);
    if data.len() > CCM_MAX_LEN {
        log::error!("AES-CCM: the message is too long");
        out.fill(0);
        return out;
    }
    let (text, mac) = out.split_at_mut(data.len());
    mac.copy_from_slice(&ccm_mac(key, nonce, text));
    ccm_crypt(key, nonce, text, mac);
    out
}
/// Empty if the MAC does not match.
pub fn ccm_decrypt(key: &Key, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let Some((text, mac)) = data.split_last_chunk::<CCM_MAC_SIZE>().filter(|(text, _)| text.len() <= CCM_MAX_LEN)
    else {
        log::error!("AES-CCM: invalid length {:#x}", data.len());
        return Vec::new();
    };
    let (mut text, mut mac) = (text.to_vec(), *mac);
    ccm_crypt(key, nonce, &mut text, &mut mac);
    if ccm_mac(key, nonce, &text) != mac {
        log::error!("AES-CCM: the MAC does not match");
        return Vec::new();
    }
    text
}

/// Block 0 of the key stream is for the MAC, the text starts at block 1.
fn ccm_crypt(key: &Key, nonce: &[u8; 12], text: &mut [u8], mac: &mut [u8]) {
    let mut counter = [0; 16];
    counter[0] = 2; // Bytes of the length, minus 1.
    counter[1..13].copy_from_slice(nonce);
    let mut cipher = ctr::Ctr128BE::<Aes128>::new(key.into(), &counter.into());
    cipher.apply_keystream(mac);
    cipher.seek(16u32);
    cipher.apply_keystream(text);
}
fn ccm_mac(key: &Key, nonce: &[u8; 12], text: &[u8]) -> [u8; CCM_MAC_SIZE] {
    let cipher = Aes128::new(key.into());
    let mut mac = [0; 16];
    mac[0] = 7 << 3 | 2; // A MAC of 16 bytes, no header, three bytes for the length.
    mac[1..13].copy_from_slice(nonce);
    // The largest length rounds up to 0x100_0000, of which the C++ keeps the low bytes too.
    mac[13..].copy_from_slice(&(text.len().next_multiple_of(16) as u32).to_be_bytes()[1..]);
    cipher.encrypt_block((&mut mac).into());
    for block in text.chunks(16) {
        mac.iter_mut().zip(block).for_each(|(mac, byte)| *mac ^= byte);
        cipher.encrypt_block((&mut mac).into());
    }
    mac
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    impl Keys {
        pub(crate) fn set_root_public_key(&mut self, key: ecc::PublicKey) {
            self.ecc_root = Some(key);
        }
    }
    pub(crate) fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    fn pattern(factor: u8, start: u8) -> Key {
        std::array::from_fn(|i| (i as u8).wrapping_mul(factor).wrapping_add(start))
    }

    /// All values are made up.
    fn sample() -> String {
        let [x, y, constant] = [pattern(17, 3), pattern(29, 200), pattern(245, 255)].map(|key| hex(&key));
        format!(
            "slot0x2CKeyX={x}\n\
             # before the first section\n\
             :AES\n\
             slot0x2CKeyX={x}\nslot0x2CKeyY={y}\n\
             slot0x3DKeyX={x}\nslot0x3DKeyN={y}\ncommon0={constant}\ncommon5={y}\ncommon6={y}\n\
             slot0x39KeyX={x}\nslot0x39KeyY={x}\ndlpKeyY={y}\nnfcKeyY={constant}\n\
             slot0x35KeyX={x}\nmovableKeyY={y}\nmovableCmacY={constant}\n\
             otpKey={x}\notpIV={y}\nnfcIv={x}\ndlpChecksumModIv={y}\n\
             nfcSecret0Phrase=0102\nnfcSecret0Seed=03\nnfcSecret0HmacKey=04\n\
             nfcSecret1Phrase=05\nnfcSecret1Seed=0607\nnfcSecret1HmacKey=08\n\
             generatorConstant={constant}\n\
             :RSA\nticketWrapExp=03\nticketWrapMod=0b0c  \nesRootMod=05\nslot0x00X=11\nslot0x00M=22\nslot0x00P=33\n\
             :ECC\nrootPublicXY={}\n",
            "ab".repeat(60)
        )
    }

    #[test]
    fn scrambler_is_the_one_of_the_cpp() {
        let keys = Keys::parse(&sample());
        let expected = "414b997fe6e25540527a80c896232df7";
        assert_eq!(hex(&keys.normal(0x2C).unwrap()), expected);
        assert_eq!(hex(&keys.with_y(0x2C, &pattern(29, 200)).unwrap()), expected);
        assert_eq!(hex(&keys.common(5).unwrap()), expected);
        assert_eq!(hex(&keys.dlp_nfc(false).unwrap()), expected);
        assert_eq!(hex(&keys.movable(false).unwrap()), expected);
    }

    #[test]
    fn slots_and_their_choices() {
        let keys = Keys::parse(&sample());
        // The key N of the slot is for the slot alone, not for the common keys.
        assert_eq!(keys.normal(slot::TICKET_COMMON), Some(pattern(29, 200)));
        assert_eq!(keys.common(0), keys.with_y(0x2C, &pattern(245, 255)));
        assert_eq!((keys.common(1), keys.common(6)), (None, None));
        assert_ne!(keys.dlp_nfc(true), keys.dlp_nfc(false));
        assert_eq!(keys.movable(true), keys.dlp_nfc(true));
        assert!(keys.has_x(0x2C) && !keys.has_x(0x25) && !keys.has_x(0x40));
        assert_eq!((keys.normal(0x25), keys.normal(0x40)), (None, None));
        assert_eq!(keys.otp(), Some((pattern(17, 3), pattern(29, 200))));
        assert_eq!((keys.nfc_iv(), keys.dlp_checksum_iv()), (Some(pattern(17, 3)), Some(pattern(29, 200))));
        assert_eq!(keys.nfc_secret(false).unwrap().phrase, [1, 2]);
        assert_eq!(keys.nfc_secret(true).unwrap().seed, [6, 7]);
    }

    #[test]
    fn other_sections() {
        let keys = Keys::parse(&sample());
        let wrap = keys.rsa(RsaSlot::TicketWrap).unwrap();
        assert_eq!((&wrap.exponent[..], &wrap.modulus[..], &wrap.private), (&[3][..], &[0x0B, 0x0C][..], &None));
        assert_eq!(keys.rsa(RsaSlot::Numbered(0)).unwrap().private, Some(vec![0x33]));
        // Half a key is none.
        assert!(keys.rsa(RsaSlot::EsRoot).is_none() && keys.rsa(RsaSlot::Numbered(1)).is_none());
        assert_eq!(keys.root_public_key().unwrap().to_bytes(), [0xAB; 60]);
    }

    /// In the C++ setting X or Y makes the normal key anew or removes it.
    #[test]
    fn the_last_line_of_a_slot_wins() {
        let (x, y) = (hex(&pattern(17, 3)), hex(&pattern(29, 200)));
        let normal = |lines: String| Keys::parse(&format!(":AES\ngeneratorConstant={x}\n{lines}")).normal(1);
        assert_eq!(normal(format!("slot0x01KeyX={x}\nslot0x01KeyY={y}\nslot0x01KeyN={y}")), Some(pattern(29, 200)));
        assert_ne!(normal(format!("slot0x01KeyX={x}\nslot0x01KeyN={y}\nslot0x01KeyY={y}")), Some(pattern(29, 200)));
        assert_eq!(normal(format!("slot0x01KeyN={y}\nslot0x01KeyX={x}")), None);
    }

    #[test]
    fn damaged_files() {
        let x = hex(&pattern(17, 3));
        let text = format!(
            ":AES\r\nslot0x01KeyN={x}\r\nslot0x02KeyN={}\nslot0x03KeyN\nslot0x04KeyN=zz{x}\nslot0x05KeyN={x}ff\n\
             slot0x08KeyN={x} # of a console\n\
             slot0x06KeyQ={x}\nslot0x40KeyN={x}\nslot0xKeyN={x}\nnfcSecret\nnfcSecret2Seed=00\nnfcSecret0=00\nfoo={x}\n\
             :OTHER\nslot0x07KeyN={x}\n:RSA\nslot0x04X=00\nslot0x00\nslot0x\u{e9}=00\n:ECC\nrootPublicXY=00",
            &x[2..]
        );
        let keys = Keys::parse(&text);
        let found: Vec<usize> = (0..0x40).filter(|slot| keys.normal(*slot).is_some()).collect();
        assert_eq!(found, [1, 5, 8]);
        assert!(keys.rsa.is_empty() && keys.root_public_key().is_none() && keys.nfc_secret(false).is_none());
        assert!(Keys::default().normal(0).is_none());
        // Without the constant there is no derived key.
        assert!(Keys::parse(&format!(":AES\nslot0x01KeyX={x}\nslot0x01KeyY={x}")).normal(1).is_none());
        // Zeros are what a missing key was in the C++.
        assert!(Keys::parse(&format!(":AES\notpKey={x}\notpIV={}", "0".repeat(32))).otp().is_none());
    }

    #[test]
    fn counter_carries_within_its_lower_half() {
        let mut iv = [0xFF; 16];
        iv[3] = 1;
        assert_eq!(hex(&advance_counter(&iv, 0x102)), "ffffff01ffffffff0000000000000101");
    }

    /// From ccm.cpp with Crypto++.
    #[test]
    fn ccm_vectors() {
        let (key, nonce) = (pattern(1, 0), *pattern(7, 1).first_chunk().unwrap());
        for (len, expected) in [
            (0, "f7a5734524ebfc5cbba9f1771f7a5394"),
            (1, "978a49662b4cebe20484eb7b1dfb75cd7f"),
            (15, "97e60b5f9314c4220bebf135e34d4abd965f6b1ef7d3e796f338358ec95b19"),
            (16, "97e60b5f9314c4220bebf135e34d4afaf8cb6d141957925d25b9194f9ff22e40"),
            (17, "97e60b5f9314c4220bebf135e34d4afafef0cdf5d846960a9550e1a8a474b5ffd1"),
            (32, "97e60b5f9314c4220bebf135e34d4afafef14c074b2c81c71d0eba6f30601671648509e182d8d8bbbd9e14682b0e2d0c"),
            (
                45,
                "97e60b5f9314c4220bebf135e34d4afafef14c074b2c81c71d0eba6f30601671aefe3a7e262df50deacc480139be752f95dd6138617f7a55782cfc6edb",
            ),
        ] {
            let text: Vec<u8> = (0..len).map(|i| i * 3 + 5).collect();
            let sealed = ccm_encrypt(&key, &nonce, &text);
            assert_eq!(hex(&sealed), expected);
            assert_eq!(ccm_decrypt(&key, &nonce, &sealed), text);
            let mut bad = sealed;
            bad[usize::from(len) / 2] ^= 0x80;
            assert_eq!(ccm_decrypt(&key, &nonce, &bad), Vec::<u8>::new());
        }
        assert_eq!(ccm_decrypt(&key, &nonce, &[0; 15]), Vec::<u8>::new());
    }

    /// Whole blocks need no rounding, so there it is the standard's CCM.
    #[test]
    fn ccm_of_whole_blocks_is_standard() {
        use ccm::aead::{Aead, KeyInit};
        let (key, nonce) = (pattern(31, 9), [0x5A; 12]);
        let standard = ccm::Ccm::<Aes128, ccm::consts::U16, ccm::consts::U12>::new(&key.into());
        for len in [0, 16, 4096] {
            let text = vec![0xC3; len];
            assert_eq!(ccm_encrypt(&key, &nonce, &text), standard.encrypt(&nonce.into(), &text[..]).unwrap());
        }
        let text = [0xC3; 17];
        assert_ne!(ccm_encrypt(&key, &nonce, &text), standard.encrypt(&nonce.into(), &text[..]).unwrap());
    }

    #[test]
    fn ccm_length_limit() {
        let (key, nonce) = ([1; 16], [2; 12]);
        let longest = vec![3; CCM_MAX_LEN];
        assert_eq!(ccm_decrypt(&key, &nonce, &ccm_encrypt(&key, &nonce, &longest)), longest);
        assert!(ccm_encrypt(&key, &nonce, &vec![3; CCM_MAX_LEN + 1]).iter().all(|byte| *byte == 0));
    }
}
