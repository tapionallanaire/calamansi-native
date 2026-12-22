// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ps. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ps:ps`: AES with the console's keys, and random numbers. Its signatures are missing in the C++ too.

use crate::ssl;
use aes::Aes128;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader,
    StateWriter,
};
use cal3ds_fs::aes_keys::{self, Iv, Key, Keys, slot};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cbc::cipher::block_padding::NoPadding;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, StreamCipher};

/// 0xC90107E8 for CCM, which has a command of its own. The other two stand where the C++ ends the program.
const fn wrong_argument(what: ErrorDescription) -> ResultCode {
    ResultCode::new(what as u32, ErrorModule::PS, ErrorSummary::WrongArgument, ErrorLevel::Status)
}

#[derive(Clone, Copy, PartialEq)]
enum Algorithm {
    CbcEncrypt,
    CbcDecrypt,
    /// The same both ways.
    Ctr,
}
/// Returns the IV or counter to go on with. For CBC, `data` is whole blocks.
fn crypt(algorithm: Algorithm, key: &Key, iv: &Iv, data: &mut [u8]) -> Iv {
    let last_block = |data: &[u8]| *data.last_chunk().unwrap_or(iv);
    let len = data.len();
    match algorithm {
        Algorithm::CbcEncrypt => {
            let cipher = cbc::Encryptor::<Aes128>::new(key.into(), iv.into());
            cipher.encrypt_padded_mut::<NoPadding>(data, len).expect("whole blocks");
            last_block(data)
        }
        Algorithm::CbcDecrypt => {
            let next = last_block(data);
            let cipher = cbc::Decryptor::<Aes128>::new(key.into(), iv.into());
            cipher.decrypt_padded_mut::<NoPadding>(data).expect("whole blocks");
            next
        }
        Algorithm::Ctr => {
            ctr::Ctr128BE::<Aes128>::new(key.into(), iv.into()).apply_keystream(data);
            // A block at the end that is not whole does not count.
            aes_keys::advance_counter(iv, len as u64 / 16)
        }
    }
}
/// Slot and key of a key type. `None` for one that does not exist.
fn key_of(keys: &Keys, key_type: u8) -> Option<(usize, Option<Key>)> {
    let slot = match key_type {
        0 => slot::SSL,
        1 => slot::UDS_DATA,
        2 => slot::APT_WRAP,
        3 => slot::BOSS_DATA,
        4 => 0x32, // Its use is not known.
        6 => slot::CECD_DATA,
        8 => slot::FRD,
        // Two key Ys share this slot. 3dbrew says that Process9 replaces the key Y for type 9.
        5 | 9 => return Some((slot::DLP_NFC_DATA, keys.dlp_nfc(key_type == 9))),
        // Type 7 gives no error on a real 3DS, and data encrypted with a key that nobody knows.
        _ => return None,
    };
    Some((slot, keys.normal(slot)))
}

pub struct Ps;
impl Module for Ps {
    const NAME: &'static str = "PS";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "ps:ps", kind: PortKind::Service, max_sessions: 10, commands: PS_PS }];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Ps {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

static PS_PS: &[Command<Ps>] = &[
    Command { id: 0x0001, name: "SignRsaSha256", run: None },
    Command { id: 0x0002, name: "VerifyRsaSha256", run: None },
    Command { id: 0x0004, name: "EncryptDecryptAes", run: Some(Ps::encrypt_decrypt_aes) },
    Command { id: 0x0005, name: "EncryptSignDecryptVerifyAesCcm", run: None },
    Command { id: 0x0006, name: "GetRomId", run: None },
    Command { id: 0x0007, name: "GetRomId2", run: None },
    Command { id: 0x0008, name: "GetRomMakerCode", run: None },
    Command { id: 0x0009, name: "GetCTRCardAutoStartupBit", run: None },
    Command { id: 0x000A, name: "GetLocalFriendCodeSeed", run: None },
    Command { id: 0x000B, name: "GetDeviceId", run: None },
    Command { id: 0x000C, name: "SeedRNG", run: None },
    Command { id: 0x000D, name: "GenerateRandomBytes", run: Some(Ps::generate_random_bytes) },
    Command { id: 0x000E, name: "InterfaceForPXI_0x04010084", run: None },
    Command { id: 0x000F, name: "InterfaceForPXI_0x04020082", run: None },
    Command { id: 0x0010, name: "InterfaceForPXI_0x04030044", run: None },
    Command { id: 0x0011, name: "InterfaceForPXI_0x04040044", run: None },
];

// Handlers of the tables above.
impl Ps {
    fn encrypt_decrypt_aes(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [len, _dest_size] = args.raw::<[u32; 2]>()?;
        let iv: Iv = args.raw()?;
        let (algorithm, key_type) = (args.raw::<u8>()?, args.raw::<u8>()?);
        let (source, destination) = (args.mapped()?, args.mapped()?);
        log::debug!(target: "Service.PS", "called algorithm={algorithm} key_type={key_type}");

        let Some((slot, key)) = key_of(aes_keys::keys(), key_type) else {
            log::error!(target: "Service.PS", "Key type {key_type} is invalid");
            return Err(wrong_argument(ErrorDescription::InvalidEnumValue));
        };
        if key.is_none() {
            log::error!(
                target: "Service.PS",
                "Key {slot:#04X} is not available, encryption/decryption will not be correct"
            );
        }
        let algorithm = match algorithm {
            0 => Algorithm::CbcEncrypt,
            1 => Algorithm::CbcDecrypt,
            2 | 3 => Algorithm::Ctr,
            4 | 5 => {
                let error = wrong_argument(ErrorDescription::InvalidSection);
                r.reply(error, 1, 4).mapped(&source).mapped(&destination);
                return Ok(());
            }
            _ => {
                log::error!(target: "Service.PS", "Algorithm {algorithm} is invalid");
                return Err(wrong_argument(ErrorDescription::InvalidEnumValue));
            }
        };
        let len = if algorithm == Algorithm::Ctr { len } else { len & !15 };
        if len == 0 && algorithm != Algorithm::Ctr {
            // A real 3DS calls svcBreak.
            log::error!(target: "Service.PS", "CBC of less than a block");
            return Err(wrong_argument(ErrorDescription::InvalidSize));
        }
        // Looked at before so much memory is taken for it.
        if len > source.len() {
            log::error!(target: "Service.PS", "{len:#X} bytes of a buffer of {:#X}", source.len());
            return Err(INVALID_BUFFER_DESCRIPTOR);
        }

        let mut data = vec![0; len as usize];
        source.read(0, &mut data)?;
        let next_iv = crypt(algorithm, &key.unwrap_or_default(), &iv, &mut data);
        destination.write(0, &data)?;
        r.reply(ResultCode::SUCCESS, 5, 4).raw(next_iv).mapped(&source).mapped(&destination);
        Ok(())
    }
    fn generate_random_bytes(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        ssl::fill_with_random(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use aes::cipher::{BlockEncrypt, KeyInit};
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{header, mapped_buffer};
    use cal3ds_kernel::process::perm;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.as_bytes().chunks(2).map(|pair| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap()).collect()
    }
    fn block(hex: &str) -> [u8; 16] {
        bytes(hex).try_into().unwrap()
    }
    // NIST SP 800-38A, F.2.1 and F.5.1.
    const KEY: &str = "2b7e151628aed2a6abf7158809cf4f3c";
    const PLAIN: &str = "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
        30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710";
    const CBC_IV: &str = "000102030405060708090a0b0c0d0e0f";
    const CBC: &str = "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2\
        73bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a7";
    const CTR_IV: &str = "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff";
    const CTR: &str = "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff\
        5ae4df3edbd5d35e5b4f09020db03eab1e031dda2fbe03d1792170a0f3009cee";

    #[test]
    fn nist_vectors_in_one_call_and_in_two() {
        let key = block(KEY);
        let vectors = [
            (Algorithm::CbcEncrypt, CBC_IV, PLAIN, CBC, block(&CBC[96..])),
            (Algorithm::CbcDecrypt, CBC_IV, CBC, PLAIN, block(&CBC[96..])),
            (Algorithm::Ctr, CTR_IV, PLAIN, CTR, block("f0f1f2f3f4f5f6f7f8f9fafbfcfdff03")),
            (Algorithm::Ctr, CTR_IV, CTR, PLAIN, block("f0f1f2f3f4f5f6f7f8f9fafbfcfdff03")),
        ];
        for (algorithm, iv, input, output, next) in vectors {
            for split in [0, 16, 48, 64] {
                let mut data = bytes(input);
                let (first, second) = data.split_at_mut(split);
                let middle = crypt(algorithm, &key, &block(iv), first);
                assert_eq!(crypt(algorithm, &key, &middle, second), next);
                assert_eq!(data, bytes(output));
            }
        }
    }

    #[test]
    fn the_counter_counts_whole_blocks_and_carries_into_64_bits_only() {
        let key = block(KEY);
        let mut data = bytes(&PLAIN[..62]);
        assert_eq!(crypt(Algorithm::Ctr, &key, &block(CTR_IV), &mut data), block("f0f1f2f3f4f5f6f7f8f9fafbfcfdff00"));
        assert_eq!(data, bytes(&CTR[..62]));
        // The key stream itself carries further than the counter that is returned.
        let iv = block("000000000000000affffffffffffffff");
        let mut data = [0; 32];
        assert_eq!(crypt(Algorithm::Ctr, &key, &iv, &mut data), block("000000000000000a0000000000000001"));
        let mut second = block("000000000000000b0000000000000000").into();
        Aes128::new(&key.into()).encrypt_block(&mut second);
        assert_eq!(data[16..], second[..]);
    }

    #[test]
    fn key_types_and_their_slots() {
        // Made up.
        let mut text = String::from(":AES\ngeneratorConstant=00000000000000000000000000000001\n");
        for slot in [0x0D, 0x2D, 0x31, 0x38, 0x32, 0x2E, 0x36] {
            text += &format!("slot0x{slot:02X}KeyN={slot:032X}\n");
        }
        text += "slot0x39KeyX=00000000000000000000000000000000\n";
        text += "dlpKeyY=00000000000000000000000000000001\nnfcKeyY=00000000000000000000000000000003\n";
        let keys = Keys::parse(&text);
        for (key_type, slot) in [(0, 0x0D), (1, 0x2D), (2, 0x31), (3, 0x38), (4, 0x32), (6, 0x2E), (8, 0x36)] {
            assert_eq!(key_of(&keys, key_type), Some((slot, Some((slot as u128).to_be_bytes()))));
        }
        // (0 ^ Y) + 1, rotated by 87.
        for (key_type, sum) in [(5, 2u128), (9, 4)] {
            assert_eq!(key_of(&keys, key_type), Some((0x39, Some((sum << 87).to_be_bytes()))));
        }
        for key_type in [7, 10, 0xFF] {
            assert_eq!(key_of(&keys, key_type), None);
        }
        assert_eq!(key_of(&Keys::default(), 0), Some((0x0D, None)));
    }

    #[test]
    fn a_program_encrypts_and_decrypts() {
        let mut rig = Rig::new();
        install::<Ps>(&mut rig.m);
        let session = rig.connect("ps:ps").unwrap();
        let (from, to) = (rig.memory(), rig.memory().offset(0x100));
        let buffers = [mapped_buffer(64, perm::READ), from.0, mapped_buffer(64, perm::WRITE), to.0];
        let call = |rig: &mut Rig, len: u32, algorithm: u32, key_type: u32| {
            let mut command = vec![header(4, 8, 4), len, 0];
            command.extend_from_slice(bytemuck::cast_slice(&bytes(CBC_IV)));
            command.extend_from_slice(&[algorithm, key_type]);
            command.extend_from_slice(&buffers);
            rig.space().write(to, [0u8; 64]);
            let reply = rig.call(&session, &command);
            (reply, rig.space().read::<[u8; 64]>(to))
        };
        let plain: [u8; 64] = bytes(PLAIN).try_into().unwrap();
        rig.space().write(from, plain);
        // No keys were loaded, so the key is 0, as in the C++. 47 bytes are two blocks.
        let mut expected = plain[..32].to_vec();
        let next = crypt(Algorithm::CbcEncrypt, &[0; 16], &block(CBC_IV), &mut expected);
        let (reply, data) = call(&mut rig, 47, 0, 0);
        assert_eq!((reply[0], reply[1]), (0x0004_0144, 0));
        assert_eq!(bytemuck::cast_slice::<u32, u8>(&reply[2..6]), next);
        assert_eq!(reply[6..10], buffers);
        assert_eq!((&data[..32], &data[32..]), (&expected[..], &[0; 32][..]));

        // CTR takes any length, 0 too.
        let mut expected = plain[..47].to_vec();
        crypt(Algorithm::Ctr, &[0; 16], &block(CBC_IV), &mut expected);
        for algorithm in [2, 3] {
            let (reply, data) = call(&mut rig, 47, algorithm, 1);
            assert_eq!((reply[1], reply[5], &data[..47]), (0, 0x110E_0D0C, &expected[..]));
            assert_eq!(
                call(&mut rig, 0, algorithm, 1).0[1..6],
                [0, 0x0302_0100, 0x0706_0504, 0x0B0A_0908, 0x0F0E_0D0C]
            );
        }

        for algorithm in [4, 5] {
            let (reply, data) = call(&mut rig, 32, algorithm, 0);
            assert_eq!((&reply[..2], &reply[2..6]), (&[0x0004_0044, 0xC901_07E8][..], &buffers[..]));
            assert_eq!(data, [0; 64]);
        }
        // Nothing of this ends the program, as it does in the C++.
        let wrong = [(32, 0, 7), (32, 0, 10), (32, 6, 0), (15, 0, 0), (0, 1, 0), (65, 2, 0), (u32::MAX, 0, 0)];
        for (len, algorithm, key_type) in wrong {
            let (reply, data) = call(&mut rig, len, algorithm, key_type);
            assert_eq!((reply[0], reply[1] >> 31, data), (header(4, 1, 0), 1, [0; 64]), "{len} {algorithm} {key_type}");
        }
    }
}
