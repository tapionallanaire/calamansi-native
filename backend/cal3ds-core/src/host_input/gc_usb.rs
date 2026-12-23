// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: the USB calls of the GameCube adapter, through the libusb of the system.

use super::gc_adapter::REPORT_SIZE;
use cal3ds_common::host::open_library;
use libloading::Library;
use std::ffi::{c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;

const VENDOR: u16 = 0x057E;
const PRODUCT: u16 = 0x0337;
const ERROR_NOT_SUPPORTED: c_int = -12;
const ENDPOINT_IN: u8 = 0x80;
const INTERFACE: c_int = 0;
/// Milliseconds. 0 would wait for ever.
const TRANSFER_TIMEOUT: c_uint = 16;

// The descriptors as libusb.h has them.
#[repr(C)]
struct ConfigDescriptor {
    /// Lengths, types and numbers up to `bNumInterfaces`.
    _start: [u8; 4],
    interface_count: u8,
    _rest: [u8; 4],
    interfaces: *const Interface,
    _extra: *const u8,
    _extra_length: c_int,
}
#[repr(C)]
struct Interface {
    settings: *const InterfaceDescriptor,
    setting_count: c_int,
}
#[repr(C)]
struct InterfaceDescriptor {
    _start: [u8; 4],
    endpoint_count: u8,
    _rest: [u8; 4],
    endpoints: *const EndpointDescriptor,
    _extra: *const u8,
    _extra_length: c_int,
}
#[repr(C)]
struct EndpointDescriptor {
    _start: [u8; 2],
    address: u8,
    _attributes: u8,
    _packet_size: u16,
    _rest: [u8; 3],
    _extra: *const u8,
    _extra_length: c_int,
}

/// # Safety
/// `data` and `count` must be what a descriptor of libusb says, and the descriptor must live for `'a`.
unsafe fn list<'a, T>(data: *const T, count: usize) -> &'a [T] {
    if data.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(data, count) } }
}

macro_rules! functions {
    ($($name:ident = $symbol:literal: fn($($arg:ty),*) $(-> $result:ty)?;)*) => {
        /// The functions of the library. They are good as long as `_library` is open.
        struct Functions {
            $($name: unsafe extern "system" fn($($arg),*) $(-> $result)?,)*
            _library: Arc<Library>,
        }
        impl Functions {
            fn load(library: Arc<Library>) -> Result<Self, libloading::Error> {
                // SAFETY: the types are those of libusb.h, where the API has been stable since 1.0.
                unsafe { Ok(Self { $($name: *library.get($symbol)?,)* _library: library }) }
            }
        }
    };
}
type Context = *mut c_void;
type Device = *mut c_void;
type RawHandle = *mut c_void;
functions! {
    init = b"libusb_init\0": fn(*mut Context) -> c_int;
    exit = b"libusb_exit\0": fn(Context);
    open = b"libusb_open_device_with_vid_pid\0": fn(Context, u16, u16) -> RawHandle;
    close = b"libusb_close\0": fn(RawHandle);
    device = b"libusb_get_device\0": fn(RawHandle) -> Device;
    kernel_driver_active = b"libusb_kernel_driver_active\0": fn(RawHandle, c_int) -> c_int;
    detach_kernel_driver = b"libusb_detach_kernel_driver\0": fn(RawHandle, c_int) -> c_int;
    claim = b"libusb_claim_interface\0": fn(RawHandle, c_int) -> c_int;
    release = b"libusb_release_interface\0": fn(RawHandle, c_int) -> c_int;
    config = b"libusb_get_config_descriptor\0": fn(Device, u8, *mut *mut ConfigDescriptor) -> c_int;
    free_config = b"libusb_free_config_descriptor\0": fn(*mut ConfigDescriptor);
    control = b"libusb_control_transfer\0": fn(RawHandle, u8, u8, u16, u16, *mut u8, u16, c_uint) -> c_int;
    interrupt = b"libusb_interrupt_transfer\0": fn(RawHandle, u8, *mut u8, c_int, *mut c_int, c_uint) -> c_int;
}

struct Session {
    functions: Functions,
    context: Context,
}
// SAFETY: libusb may be used from any thread.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: every handle holds the session, so none is open any more.
        unsafe { (self.functions.exit)(self.context) }
    }
}

pub struct Usb(Arc<Session>);

impl Usb {
    pub fn load() -> Option<Self> {
        let names: &[&str] = if cfg!(windows) {
            &["libusb-1.0.dll"]
        } else if cfg!(target_vendor = "apple") {
            &["libusb-1.0.0.dylib", "libusb-1.0.dylib"]
        } else {
            &["libusb-1.0.so.0", "libusb-1.0.so"]
        };
        let functions = Functions::load(open_library(names)?)
            .map_err(|error| log::error!("libusb could not be used: {error}"))
            .ok()?;
        let mut context = ptr::null_mut();
        // SAFETY: `context` is written before the call returns.
        let result = unsafe { (functions.init)(&mut context) };
        if result != 0 {
            log::error!("libusb could not be initialized. failed with error = {result}");
            return None;
        }
        Some(Self(Arc::new(Session { functions, context })))
    }

    /// The adapter, if it is there and lets us in: a function that reads one report.
    pub fn open(&self) -> Option<impl FnMut(&mut [u8; REPORT_SIZE]) -> usize + use<>> {
        // SAFETY: the context is open.
        let raw = unsafe { (self.0.functions.open)(self.0.context, VENDOR, PRODUCT) };
        if raw.is_null() {
            return None;
        }
        let mut handle = Handle { session: self.0.clone(), raw, claimed: false };
        handle.take_interface()?;
        let (input, output) = handle.endpoints()?;
        // Seems to clear the "busy" state that the adapter keeps when it was unplugged without warning.
        handle.transfer(output, &mut [0x13]);
        Some(move |report: &mut [u8; REPORT_SIZE]| handle.transfer(input, report))
    }
}

struct Handle {
    session: Arc<Session>,
    raw: RawHandle,
    claimed: bool,
}

impl Handle {
    fn take_interface(&mut self) -> Option<()> {
        let usb = &self.session.functions;
        // SAFETY: the handle is open, and no call here takes data.
        unsafe {
            // Adapters of other makers send wrong reports without this.
            let result = (usb.control)(self.raw, 0x21, 11, 0x0001, 0, ptr::null_mut(), 0, 1000);
            if result < 0 {
                log::error!("libusb_control_transfer failed with error= {result}");
            }

            let mut result = (usb.kernel_driver_active)(self.raw, INTERFACE);
            if result == 1 {
                result = (usb.detach_kernel_driver)(self.raw, INTERFACE);
                if result != 0 && result != ERROR_NOT_SUPPORTED {
                    log::error!("libusb_detach_kernel_driver failed with error = {result}");
                }
            }
            if result != 0 && result != ERROR_NOT_SUPPORTED {
                return None;
            }

            let result = (usb.claim)(self.raw, INTERFACE);
            if result != 0 {
                log::error!("libusb_claim_interface failed with error = {result}");
                return None;
            }
        }
        self.claimed = true;
        Some(())
    }

    /// The addresses of the last endpoint in each direction, in and out. 0 where there is none.
    fn endpoints(&self) -> Option<(u8, u8)> {
        let usb = &self.session.functions;
        let mut config = ptr::null_mut();
        // SAFETY: the handle is open, and `config` is written if the result is 0.
        let result = unsafe { (usb.config)((usb.device)(self.raw), 0, &mut config) };
        if result != 0 {
            log::error!("libusb_get_config_descriptor failed with error = {result}");
            return None;
        }
        let (mut input, mut output) = (0, 0);
        // SAFETY: libusb filled the descriptors in, and they live until they are freed below.
        unsafe {
            for interface in list((*config).interfaces, (*config).interface_count.into()) {
                for setting in list(interface.settings, interface.setting_count.max(0) as usize) {
                    for endpoint in list(setting.endpoints, setting.endpoint_count.into()) {
                        let which = if endpoint.address & ENDPOINT_IN != 0 { &mut input } else { &mut output };
                        *which = endpoint.address;
                    }
                }
            }
            (usb.free_config)(config);
        }
        Some((input, output))
    }

    /// The number of bytes that were moved.
    fn transfer(&self, endpoint: u8, data: &mut [u8]) -> usize {
        let mut moved = 0;
        // SAFETY: the handle is open, and the length is that of `data`.
        unsafe {
            let length = data.len() as c_int;
            let interrupt = self.session.functions.interrupt;
            interrupt(self.raw, endpoint, data.as_mut_ptr(), length, &mut moved, TRANSFER_TIMEOUT);
        }
        moved.max(0) as usize
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let usb = &self.session.functions;
        // SAFETY: the handle is open until here.
        unsafe {
            if self.claimed {
                (usb.release)(self.raw, INTERFACE);
            }
            (usb.close)(self.raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// Of libusb.h on hosts with 64 bits.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn descriptor_layout() {
        assert_eq!((offset_of!(ConfigDescriptor, interface_count), offset_of!(ConfigDescriptor, interfaces)), (4, 16));
        assert_eq!(size_of::<Interface>(), 16);
        let endpoints = offset_of!(InterfaceDescriptor, endpoints);
        assert_eq!((offset_of!(InterfaceDescriptor, endpoint_count), endpoints), (4, 16));
        assert_eq!(size_of::<InterfaceDescriptor>(), 40);
        assert_eq!((offset_of!(EndpointDescriptor, address), size_of::<EndpointDescriptor>()), (2, 32));
    }
}
