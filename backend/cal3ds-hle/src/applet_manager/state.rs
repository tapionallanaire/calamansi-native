// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/applet_manager.h. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `svc-a-apt-manager`: the manager in a state.

use super::*;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

type Loaded<T> = Result<T, StateError>;

fn put<'w, T>(w: &mut StateWriter<'w>, value: Option<&T>, put: impl FnOnce(&mut StateWriter<'w>, &T)) {
    w.flag(value.is_some());
    if let Some(value) = value {
        put(w, value);
    }
}
fn get<'r, T>(r: &mut StateReader<'r>, get: impl FnOnce(&mut StateReader<'r>) -> Loaded<T>) -> Loaded<Option<T>> {
    if r.flag()? { get(r).map(Some) } else { Ok(None) }
}

fn put_media(w: &mut StateWriter<'_>, media: &MediaType) {
    w.pod(&(*media as u8));
}
fn get_media(r: &mut StateReader<'_>) -> Loaded<MediaType> {
    match r.pod::<u8>()? {
        0 => Ok(MediaType::Nand),
        1 => Ok(MediaType::Sdmc),
        2 => Ok(MediaType::GameCard),
        _ => Err(StateError::Invalid("no such medium")),
    }
}
fn put_title(w: &mut StateWriter<'_>, (title_id, media): &(u64, MediaType)) {
    w.pod(title_id);
    put_media(w, media);
}
fn get_title(r: &mut StateReader<'_>) -> Loaded<(u64, MediaType)> {
    Ok((r.pod()?, get_media(r)?))
}
fn put_slot(w: &mut StateWriter<'_>, slot: Option<Slot>) {
    put(w, slot.as_ref(), |w, slot| w.pod(&(*slot as u8)));
}
fn get_slot(r: &mut StateReader<'_>) -> Loaded<Option<Slot>> {
    get(r, |r| Slot::ALL.get(usize::from(r.pod::<u8>()?)).copied().ok_or(StateError::Invalid("no such place")))
}
fn get_signal(r: &mut StateReader<'_>) -> Loaded<SignalType> {
    SignalType::from_raw(r.pod()?).ok_or(StateError::Invalid("no such signal"))
}
fn get_object(r: &mut StateReader<'_>) -> Loaded<KRef> {
    r.object()?.ok_or(StateError::Invalid("an object of APT is missing"))
}

fn put_parameter(w: &mut StateWriter<'_>, parameter: &MessageParameter) {
    w.pod(&[parameter.sender.0, parameter.destination.0, parameter.signal as u32]);
    w.object(parameter.object.as_ref());
    w.slice(&parameter.buffer);
}
fn get_parameter(r: &mut StateReader<'_>) -> Loaded<MessageParameter> {
    Ok(MessageParameter {
        sender: AppletId(r.pod()?),
        destination: AppletId(r.pod()?),
        signal: get_signal(r)?,
        object: r.object()?,
        buffer: r.vec()?,
    })
}

impl Place {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.id.0);
        w.pod(&self.title_id);
        put(w, self.media.as_ref(), put_media);
        w.flag(self.registered);
        w.flag(self.loaded);
        w.pod(&self.attributes.0);
        w.pod(&(self.notification as u32));
        w.object(Some(&self.notification_event));
        w.object(Some(&self.parameter_event));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Loaded<()> {
        *self = Self {
            id: AppletId(r.pod()?),
            title_id: r.pod()?,
            media: get(r, get_media)?,
            registered: r.flag()?,
            loaded: r.flag()?,
            attributes: AppletAttributes(r.pod()?),
            notification: Notification::from_raw(r.pod()?).ok_or(StateError::Invalid("no such notification"))?,
            notification_event: get_object(r)?,
            parameter_event: get_object(r)?,
        };
        Ok(())
    }
}

impl State for AppletManager {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"APTM", 1, |w| {
            w.object(Some(&self.lock));
            self.places.iter().for_each(|place| place.save(w));
            put_slot(w, self.active);
            put(w, self.next_parameter.as_ref(), put_parameter);
            put(w, self.delayed_parameter.as_ref(), put_parameter);

            put_title(w, &self.jump.next);
            w.pod(&(self.jump.flags as u8));
            put_title(w, &self.jump.current);
            put(w, self.start.as_ref(), put_title);
            put(w, self.deliver_arg.as_ref(), |w, arg| {
                w.slice(&arg.param);
                w.slice(&arg.hmac);
                w.pod(&arg.source_program_id);
            });
            put(w, self.sys_menu_arg.as_ref(), |w, arg| w.bytes(arg));
            put(w, self.home_menu_to_start.as_ref(), StateWriter::pod);
            put(w, self.next_app_media.as_ref(), put_media);

            put(w, self.capture_info.as_ref(), StateWriter::pod);
            put(w, self.suspended_capture_info.as_ref(), StateWriter::pod);
            // Nearly a megabyte, and only an applet shows it.
            w.slice(if self.has_active_applet() { &self.picture } else { &[] });

            put_slot(w, self.library_launcher);
            w.pod(&(self.library_closing_signal as u32));
            w.pod(&self.prepared_library.0);
            put_slot(w, self.system_launcher);
            put_slot(w, self.jumped_home_from);
            w.flag(self.closing_system);
            w.flag(self.closing_application);
            w.flag(self.application_cancelled);
            put_slot(w, self.application_close_target);
            w.flag(self.new_3ds_mode_blocked);

            w.pod(&(self.applets.len() as u32));
            for HostApplet { parent, applet } in &self.applets {
                w.pod(&[applet.id().0, parent.0]);
                applet.save(w);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Loaded<()> {
        r.section(*b"APTM", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.lock = get_object(r)?;
            self.places.iter_mut().try_for_each(|place| place.load(r))?;
            self.active = get_slot(r)?;
            self.next_parameter = get(r, get_parameter)?;
            self.delayed_parameter = get(r, get_parameter)?;

            self.jump.next = get_title(r)?;
            self.jump.flags = match r.pod::<u8>()? {
                0 => JumpFlags::UseInput,
                1 => JumpFlags::UseStored,
                2 => JumpFlags::UseCurrent,
                _ => return Err(StateError::Invalid("no such flags of a jump")),
            };
            self.jump.current = get_title(r)?;
            self.start = get(r, get_title)?;
            self.deliver_arg =
                get(r, |r| Ok(DeliverArg { param: r.vec()?, hmac: r.vec()?, source_program_id: r.pod()? }))?;
            self.sys_menu_arg = get(r, StateReader::pod)?;
            self.home_menu_to_start = get(r, StateReader::pod)?;
            self.next_app_media = get(r, get_media)?;

            self.capture_info = get(r, StateReader::pod)?;
            self.suspended_capture_info = get(r, StateReader::pod)?;
            self.picture = r.vec()?;

            self.library_launcher = get_slot(r)?;
            self.library_closing_signal = get_signal(r)?;
            self.prepared_library = AppletId(r.pod()?);
            self.system_launcher = get_slot(r)?;
            self.jumped_home_from = get_slot(r)?;
            self.closing_system = r.flag()?;
            self.closing_application = r.flag()?;
            self.application_cancelled = r.flag()?;
            self.application_close_target = get_slot(r)?;
            self.new_3ds_mode_blocked = r.flag()?;

            self.applets.clear();
            for _ in 0..r.pod::<u32>()? {
                let [id, parent] = r.pod::<[u32; 2]>()?.map(AppletId);
                let mut applet =
                    applets::create(id, parent, false).ok_or(StateError::Invalid("no such library applet"))?;
                applet.load(r)?;
                self.applets.push(HostApplet { parent, applet });
            }
            Ok(())
        })
    }
}
