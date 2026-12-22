// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! Tickets, the rights they give, and what the console proves itself with.

use super::*;
use crate::am_install::{ticket_or_bundled, trust};
use aes::Aes128;
use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::rsa::{self, RsaKey, RsaSlot};
use cal3ds_fs::title::{Certificate, Ticket};
use cal3ds_fs::title_paths::ticket_path;
use cal3ds_fs::unique::UniqueData;

/// Of a device id: a New 3DS.
const NEW_3DS: u32 = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct TicketInfo {
    pub title_id: u64,
    pub ticket_id: u64,
    pub version: u16,
    pub unused: u16,
    pub size: u32,
}
impl TicketInfo {
    fn new(ticket: &Ticket) -> Self {
        Self {
            title_id: ticket.title_id,
            ticket_id: ticket.ticket_id,
            version: ticket.title_version,
            unused: 0,
            size: ticket.loaded_size() as u32,
        }
    }
}

/// A ticket and the key it is encrypted with, which only the owner of the wrap key can read.
fn wrap(ticket: &Ticket, wrap_key: &RsaKey) -> KResult<(Vec<u8>, Vec<u8>)> {
    let mut data = ticket.to_bytes();
    data.resize(data.len().next_multiple_of(0x10), 0);
    let mut key_and_iv = [0u8; 0x20];
    getrandom::fill(&mut key_and_iv).map_err(|_| ResultCode::UNKNOWN)?;
    let (key, iv) = key_and_iv.split_at(0x10);
    let len = data.len();
    cbc::Encryptor::<Aes128>::new(key.into(), iv.into())
        .encrypt_padded_mut::<NoPadding>(&mut data, len)
        .map_err(|_| ResultCode::UNKNOWN)?;

    let modulus = wrap_key.modulus.iter().skip_while(|byte| **byte == 0).count();
    let padding = modulus.checked_sub(key_and_iv.len() + 3).ok_or(ResultCode::UNKNOWN)?;
    let mut message = vec![0, 1];
    message.resize(2 + padding, 0xFF);
    message.push(0);
    message.extend(key_and_iv);
    Ok((data, wrap_key.power(&message, modulus)))
}

/// A certificate of the console for what `title_id` signs, and the signature.
fn sign(console: &Certificate, title_id: u64, data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let field = |text: String| {
        let mut out = [0; 0x40];
        out.iter_mut().zip(text.bytes()).for_each(|(out, byte)| *out = byte);
        out
    };
    let name = field(format!("AP{title_id:016x}"));
    let certificate = Certificate::issue_ecc(console, field(console.full_name()), name, 0)?;
    Some((certificate.sign(data)?.to_bytes().to_vec(), certificate.to_bytes()))
}

fn has_rights(dirs: &UserDirs, bundle: &BundledCias, title_id: u64, ticket_id: Option<u64>, content: u16) -> bool {
    let ticket = ticket_id.and_then(|ticket_id| ticket_or_bundled(dirs, bundle, title_id, ticket_id));
    ticket.is_none_or(|ticket| ticket.has_rights(content))
}

impl Am {
    fn tickets_of(&self, title_id: u64) -> Vec<u64> {
        self.lists.lock().tickets_of(title_id).collect()
    }
    /// Tickets of a title that can be read.
    fn ticket_infos(&self, m: &Machine, title_id: u64, skip: u32, count: u32) -> Vec<TicketInfo> {
        let tickets = self.tickets_of(title_id).into_iter().skip(skip as usize);
        tickets
            .filter_map(|ticket_id| ticket_or_bundled(&m.dirs, &self.bundle, title_id, ticket_id))
            .take(count as usize)
            .map(|ticket| TicketInfo::new(&ticket))
            .collect()
    }

    pub(super) fn list_data_title_ticket_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, title_id, start) = (args.raw::<u32>()?, args.raw::<u64>()?, args.raw::<u32>()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "ticket_count={count}, title_id={title_id:016X}");
        if let Some(client) = self.artic(r) {
            let question = artic::Request::new("AMAPP_ListDataTitleTicketInfos")
                .i32(count as i32)
                .i64(title_id as i64)
                .i32(start as i32);
            return titles::ask_list(m, r, client, question, out, size_of::<TicketInfo>());
        }
        if !matches!(title_high(title_id), TITLE_HIGH_DLC | TITLE_HIGH_DATA) {
            // The C++ makes a reply with an error here, and then replaces it by the one below.
            log::error!(target: "Service.AM", "Tried to get infos for non-data title title_id={title_id:016X}");
        }
        titles::reply_list(r, &out, Ok(self.ticket_infos(m, title_id, start, count)));
        Ok(())
    }
    pub(super) fn list_ticket_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, title_id, skip) = (args.raw::<u32>()?, args.raw::<u64>()?, args.raw::<u32>()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "ticket_count={count}, title_id={title_id:016X}");
        titles::reply_list(r, &out, Ok(self.ticket_infos(m, title_id, skip, count)));
        Ok(())
    }

    fn delete_tickets(&mut self, m: &mut Machine, r: &mut Request, title_id: u64, only: Option<u64>) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        let mut lists = self.lists.lock();
        let mut tickets: Vec<_> = lists.tickets_of(title_id).collect();
        tickets.retain(|ticket_id| only.is_none_or(|only| *ticket_id == only));
        if tickets.is_empty() {
            r.reply(ALREADY_DONE, 1, 0);
            return Ok(());
        }
        let mut found = false;
        for ticket_id in tickets {
            // That of a bundle has no file.
            let path = ticket_path(&m.dirs, title_id, ticket_id);
            if files::exists(&path) {
                if let Err(error) = files::delete(&path) {
                    log::error!(target: "Service.AM", "Could not delete {}: {error}", path.display());
                }
                lists.tickets.remove(&(title_id, ticket_id));
                found = true;
            }
        }
        if !found {
            return Err(NOTHING_FOUND);
        }
        r.reply_ok();
        Ok(())
    }
    pub(super) fn delete_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let title_id: u64 = r.args().raw()?;
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        self.delete_tickets(m, r, title_id, None)
    }
    pub(super) fn delete_ticket_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (title_id, ticket_id) = (args.raw::<u64>()?, args.raw::<u64>()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X} ticket_id={ticket_id}");
        self.delete_tickets(m, r, title_id, Some(ticket_id))
    }

    pub(super) fn get_num_tickets(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let count = self.lists.lock().tickets.len() as u32;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count);
        Ok(())
    }
    /// The titles that the tickets are for.
    pub(super) fn get_ticket_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, start) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "ticket_list_count={count}, ticket_index={start}");
        let lists = self.lists.lock();
        let tickets = lists.tickets.iter().skip(start as usize).take(count as usize);
        let titles: Vec<u64> = tickets.map(|(title_id, _)| *title_id).collect();
        write_list(&out, &titles)?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(titles.len() as u32).mapped(&out);
        Ok(())
    }
    pub(super) fn get_num_ticket_ids(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let title_id: u64 = r.args().raw()?;
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        let count = self.tickets_of(title_id).len() as u32;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count);
        Ok(())
    }
    pub(super) fn get_num_tickets_of_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.get_num_ticket_ids(m, r)
    }
    pub(super) fn get_ticket_id_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, title_id, _unknown) = (args.raw::<u32>()?, args.raw::<u64>()?, args.flag()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        let mut tickets = self.tickets_of(title_id);
        tickets.truncate(count as usize);
        titles::reply_list(r, &out, Ok(tickets));
        Ok(())
    }
    pub(super) fn get_personalized_ticket_info_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "called, ticket_count={count}");
        let (dirs, bundle, lists) = (m.dirs.clone(), self.bundle.clone(), self.lists.clone());
        // TODO of the C++: find out how personalized tickets are told from others. It means to leave those of system
        // titles out, but looks at the low half of the title id, so that they are in the list.
        let work = move || -> Vec<TicketInfo> {
            let tickets: Vec<_> = lists.lock().tickets.iter().copied().collect();
            let console = UniqueData::load(&dirs);
            let tickets =
                tickets.into_iter().filter_map(|(title, ticket)| ticket_or_bundled(&dirs, &bundle, title, ticket));
            let personal = tickets.filter(|ticket| ticket.is_personal(&console));
            personal.take(count as usize).map(|ticket| TicketInfo::new(&ticket)).collect()
        };
        self.run(m, r, work, move |_, _, r, infos| {
            titles::reply_list(r, &out, Ok(infos));
            Ok(())
        })
    }

    pub(super) fn check_content_rights(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (title_id, content) = (args.raw::<u64>()?, args.raw::<u16>()?);
        log::debug!(target: "Service.AM", "tid={title_id:016x}, content_index={content}");
        let ticket_id = self.lists.lock().tickets_of(title_id).next();
        let has_rights = has_rights(&m.dirs, &self.bundle, title_id, ticket_id, content);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(has_rights);
        Ok(())
    }
    pub(super) fn check_content_rights_ignore_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.check_content_rights(m, r)
    }

    pub(super) fn export_ticket_wrapped(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (ticket_room, key_room) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let (title_id, ticket_id) = (args.raw::<u64>()?, args.raw::<u64>()?);
        let (ticket_out, key_out) = (args.mapped()?, args.mapped()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X} ticket_id={ticket_id:016X}");
        let high = title_high(title_id);
        if high & 0x48001 == 0x48001 || high == 0x40001 || high & 0x10 != 0 {
            return Err(INVALID_TITLE_IN_LIST);
        }
        if !self.lists.lock().tickets.contains(&(title_id, ticket_id)) {
            return Err(codes::NOT_FOUND);
        }
        let ticket = ticket_or_bundled(&m.dirs, &self.bundle, title_id, ticket_id).ok_or(codes::NOT_FOUND)?;
        let wrap_key = rsa::slot(RsaSlot::TicketWrap).ok_or_else(|| {
            log::error!(target: "Service.AM", "The key that tickets are wrapped with is missing");
            ResultCode::UNKNOWN
        })?;
        let (ticket, key) = wrap(&ticket, wrap_key)?;
        write_part(&ticket_out, ticket_room, &ticket)?;
        write_part(&key_out, key_room, &key)?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw([ticket.len() as u32, key.len() as u32]);
        Ok(())
    }

    pub(super) fn get_device_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = UniqueData::load(&m.dirs).otp.ok_or(NOTHING_FOUND)?.device_id;
        let id = self.shown_device_id(id, m.settings.toggle_unique_data_console_type);
        r.reply(ResultCode::SUCCESS, 3, 0).raw([0, id]);
        Ok(())
    }
    pub(super) fn shown_device_id(&self, id: u32, toggle: bool) -> u32 {
        match self.forced_new_3ds {
            Some(true) => id | NEW_3DS,
            Some(false) => id & !NEW_3DS,
            None if toggle => id ^ NEW_3DS,
            None => id,
        }
    }
    pub(super) fn get_device_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let _size: u32 = args.raw()?;
        let out = args.mapped()?;
        let certificate = UniqueData::load(&m.dirs).console_certificate.ok_or(NOTHING_FOUND)?;
        write_part(&out, out.len(), &certificate.to_bytes())?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(0u32).mapped(&out);
        Ok(())
    }
    pub(super) fn sign(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (signature_room, certificate_room) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let (title_id, size) = (args.raw::<u64>()?, args.raw::<u32>()?);
        let (data, signature_out, certificate_out) = (args.mapped()?, args.mapped()?, args.mapped()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        let data: Vec<u8> = read_list(&data, size)?;
        let console = UniqueData::load(&m.dirs).console_certificate.ok_or(NOTHING_FOUND)?;
        let (signature, certificate) = sign(&console, title_id, &data).ok_or(ResultCode::UNKNOWN)?;
        write_part(&signature_out, signature_room, &signature)?;
        write_part(&certificate_out, certificate_room, &certificate)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }

    /// One chain in four buffers.
    pub(super) fn import_certificates(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let sizes: [u32; 4] = args.raw()?;
        let mut buffers = Vec::new();
        let mut chain = Vec::new();
        for size in sizes {
            let buffer = args.mapped()?;
            chain.extend(read_list::<u8>(&buffer, size.min(buffer.len()))?);
            buffers.push(buffer);
        }
        log::debug!(target: "Service.AM", "sizes={sizes:#x?}");
        if put_off(m, r) {
            return Ok(());
        }
        let result = trust::import_certificates(&m.dirs, &chain);
        let mut reply = r.reply(cal3ds_api::code_of(&result), 1, 8);
        for buffer in &buffers {
            reply.mapped(buffer);
        }
        Ok(())
    }
    pub(super) fn import_certificate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size: u32 = args.raw()?;
        let buffer = args.mapped()?;
        log::debug!(target: "Service.AM", "size={size:#x}");
        let chain: Vec<u8> = read_list(&buffer, size.min(buffer.len()))?;
        if put_off(m, r) {
            return Ok(());
        }
        let result = trust::import_certificates(&m.dirs, &chain);
        r.reply(cal3ds_api::code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecryptMut;
    use cal3ds_fs::ecc::{PrivateKey, Signature};
    use num_bigint::BigUint;

    #[test]
    fn a_wrapped_ticket_can_be_opened_with_the_private_key() {
        // 2^521 - 1 and 2^607 - 1 are primes.
        let one = BigUint::from(1u8);
        let (p, q) = ((&one << 521u32) - &one, (&one << 607u32) - &one);
        let exponent = BigUint::from(65537u32);
        let private = exponent.modinv(&((&p - &one) * (&q - &one))).unwrap();
        // The key is stored with more room than it needs.
        let modulus = [vec![0; 3], (&p * &q).to_bytes_be()].concat();
        let key = RsaKey { modulus, exponent: exponent.to_bytes_be(), private: None };

        let ticket = Ticket::parse(&super::super::tests::ticket(0x0004_0000_0F70_0A00, 5, 3)).unwrap();
        let (mut data, wrapped) = wrap(&ticket, &key).unwrap();
        assert_eq!((data.len(), wrapped.len()), (ticket.to_bytes().len().next_multiple_of(16), 141));
        let message = BigUint::from_bytes_be(&wrapped).modpow(&private, &(p * q)).to_bytes_be();
        // The leading zero is lost in a number.
        let (padding, key_and_iv) = message.split_at(message.len() - 0x20);
        assert_eq!(padding, [vec![1], vec![0xFF; 141 - 3 - 0x20], vec![0]].concat());
        let (aes_key, iv) = key_and_iv.split_at(0x10);
        let cipher = cbc::Decryptor::<Aes128>::new(aes_key.into(), iv.into());
        let plain = cipher.decrypt_padded_mut::<NoPadding>(&mut data).unwrap();
        assert_eq!(plain[..ticket.to_bytes().len()], ticket.to_bytes());

        let short = RsaKey { modulus: vec![0xFF; 34], exponent: vec![3], private: None };
        assert_eq!(wrap(&ticket, &short), Err(ResultCode::UNKNOWN));
    }

    #[test]
    fn a_title_signs_with_a_certificate_of_the_console() {
        let field = |text: &str| {
            let mut out = [0; 0x40];
            out[..text.len()].copy_from_slice(text.as_bytes());
            out
        };
        // Any certificate with a private key can stand for that of the console.
        let unsigned = Signature::from_bytes(&[0; 0x3C]);
        let (issuer, name) = (field("Nintendo CA - G3_NintendoCTR2prod"), field("CT1234-0"));
        let console = Certificate::from_private_key(issuer, name, 0, PrivateKey::generate(), unsigned);
        let (signature, certificate) = sign(&console, 0x0004_0000_0F70_0A00, b"data").unwrap();
        // Written with the signed part at 0x80, but read with it at 0x40, both as in the C++.
        let (certificate, _) = Certificate::parse(&[&certificate[..0x40], &certificate[0x80..]].concat()).unwrap();
        assert_eq!(certificate.name_text(), "AP000400000f700a00");
        assert_eq!(certificate.issuer_text(), "Nintendo CA - G3_NintendoCTR2prod-CT1234-0");
        assert!(certificate.verify_issued_by(&console));
        assert!(certificate.verify(b"data", &Signature::from_bytes(signature.as_slice().try_into().unwrap())));
    }
}
