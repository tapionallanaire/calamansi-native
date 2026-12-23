// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/camera/ndk_camera.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `rf-delta-host-devices`: the cameras of the device, through the NDK.
//!
//! The libraries are loaded when a game first uses a camera, and declared here, because no crate has them.

use super::camera::{CameraInfo, DeviceCameras, Facing, OpenCamera, choose_size};
use super::picture::Frame;
use libloading::Library;
use parking_lot::{Condvar, Mutex};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Any of the opaque types of the NDK.
type Handle = *mut c_void;

/// `ACameraIdList`
#[repr(C)]
struct IdList {
    count: c_int,
    ids: *const *const c_char,
}
/// `ACameraMetadata_const_entry`
#[repr(C)]
struct Entry {
    tag: u32,
    kind: u8,
    count: u32,
    /// Of the kind that the tag has.
    data: *const c_void,
}
const _: () = assert!(size_of::<Entry>() == 24 && std::mem::offset_of!(Entry, data) == 16);
/// `ACameraDevice_StateCallbacks`
#[repr(C)]
struct DeviceCallbacks {
    context: *mut c_void,
    disconnected: unsafe extern "C" fn(*mut c_void, Handle),
    error: unsafe extern "C" fn(*mut c_void, Handle, c_int),
}
/// `ACameraCaptureSession_stateCallbacks`
#[repr(C)]
struct SessionCallbacks {
    context: *mut c_void,
    closed: unsafe extern "C" fn(*mut c_void, Handle),
    ready: unsafe extern "C" fn(*mut c_void, Handle),
    active: unsafe extern "C" fn(*mut c_void, Handle),
}
/// `AImageReader_ImageListener`
#[repr(C)]
struct ImageListener {
    context: *mut c_void,
    available: unsafe extern "C" fn(*mut c_void, Handle),
}

const FACING: u32 = 0x8_0005; // ACAMERA_LENS_FACING, bytes
const ORIENTATION: u32 = 0xE_000E; // ACAMERA_SENSOR_ORIENTATION, int32
const STREAM_CONFIGURATIONS: u32 = 0xD_000A; // ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS, int32[n * 4]
const FORMAT_YUV_420_888: i32 = 0x23;
const TEMPLATE_PREVIEW: c_int = 1;

/// The functions of a library, by their names.
macro_rules! functions {
    ($type:ident, $file:literal, $(fn $name:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct $type {
            $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
            /// Last, since it has the code of the others.
            _library: Library,
        }
        impl $type {
            fn load() -> Result<Self, libloading::Error> {
                // SAFETY: a library of the system, and the signatures are those of its headers.
                unsafe {
                    let library = Library::new($file)?;
                    Ok(Self { $($name: *library.get(concat!(stringify!($name), "\0").as_bytes())?,)* _library: library })
                }
            }
        }
    };
}
functions! { Camera, "libcamera2ndk.so",
    fn ACameraManager_create() -> Handle;
    fn ACameraManager_delete(Handle);
    fn ACameraManager_getCameraIdList(Handle, *mut *mut IdList) -> c_int;
    fn ACameraManager_deleteCameraIdList(*mut IdList);
    fn ACameraManager_getCameraCharacteristics(Handle, *const c_char, *mut Handle) -> c_int;
    fn ACameraManager_openCamera(Handle, *const c_char, *mut DeviceCallbacks, *mut Handle) -> c_int;
    fn ACameraMetadata_getConstEntry(Handle, u32, *mut Entry) -> c_int;
    fn ACameraMetadata_free(Handle);
    fn ACameraDevice_close(Handle) -> c_int;
    fn ACameraDevice_createCaptureSession(Handle, Handle, *const SessionCallbacks, *mut Handle) -> c_int;
    fn ACameraDevice_createCaptureRequest(Handle, c_int, *mut Handle) -> c_int;
    fn ACaptureSessionOutput_create(Handle, *mut Handle) -> c_int;
    fn ACaptureSessionOutput_free(Handle);
    fn ACaptureSessionOutputContainer_create(*mut Handle) -> c_int;
    fn ACaptureSessionOutputContainer_add(Handle, Handle) -> c_int;
    fn ACaptureSessionOutputContainer_free(Handle);
    fn ACameraOutputTarget_create(Handle, *mut Handle) -> c_int;
    fn ACameraOutputTarget_free(Handle);
    fn ACaptureRequest_addTarget(Handle, Handle) -> c_int;
    fn ACaptureRequest_free(Handle);
    fn ACameraCaptureSession_setRepeatingRequest(Handle, *mut c_void, c_int, *mut Handle, *mut c_int) -> c_int;
    fn ACameraCaptureSession_close(Handle);
}
functions! { Media, "libmediandk.so",
    fn AImageReader_new(i32, i32, i32, i32, *mut Handle) -> c_int;
    fn AImageReader_delete(Handle);
    fn AImageReader_getWindow(Handle, *mut Handle) -> c_int;
    fn AImageReader_setImageListener(Handle, *mut ImageListener) -> c_int;
    fn AImageReader_acquireLatestImage(Handle, *mut Handle) -> c_int;
    fn AImage_delete(Handle);
    fn AImage_getPlaneData(Handle, c_int, *mut *mut u8, *mut c_int) -> c_int;
    fn AImage_getPlaneRowStride(Handle, c_int, *mut i32) -> c_int;
    fn AImage_getPlanePixelStride(Handle, c_int, *mut i32) -> c_int;
}

/// The libraries and the camera manager, which every open camera keeps.
struct System {
    camera: Camera,
    media: Media,
    manager: Handle,
}
// SAFETY: the NDK's camera manager may be used from any thread.
unsafe impl Send for System {}
// SAFETY: as above.
unsafe impl Sync for System {}

impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: made in `load`, and no camera is open any more, since each has this.
        unsafe { (self.camera.ACameraManager_delete)(self.manager) }
    }
}

/// 0 is success for both libraries.
fn check(what: &str, status: c_int) -> Option<()> {
    if status != 0 {
        log::error!("Call {what} returned error {status}");
    }
    (status == 0).then_some(())
}
/// Calls a function whose last argument is where the result goes.
fn made(what: &str, call: impl FnOnce(*mut Handle) -> c_int) -> Option<Handle> {
    let mut handle = null_mut();
    check(what, call(&mut handle))?;
    (!handle.is_null()).then_some(handle)
}

struct Characteristics<'a>(&'a System, Handle);
impl Drop for Characteristics<'_> {
    fn drop(&mut self) {
        // SAFETY: made in `System::characteristics`.
        unsafe { (self.0.camera.ACameraMetadata_free)(self.1) }
    }
}
impl Characteristics<'_> {
    /// `T` is the type that the tag has.
    fn get<T: Copy>(&self, tag: u32) -> &[T] {
        let mut entry = Entry { tag: 0, kind: 0, count: 0, data: null() };
        // SAFETY: the entry points into the metadata, which lives as long as `self`.
        unsafe {
            let status = (self.0.camera.ACameraMetadata_getConstEntry)(self.1, tag, &mut entry);
            if check("ACameraMetadata_getConstEntry", status).is_none() || entry.data.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(entry.data.cast(), entry.count as usize)
        }
    }
    fn facing(&self) -> Option<Facing> {
        Some(match self.get::<u8>(FACING).first()? {
            0 => Facing::Front,
            1 => Facing::Back,
            _ => Facing::External,
        })
    }
}

impl System {
    fn load() -> Option<Self> {
        let camera = Camera::load().inspect_err(|error| log::error!("No camera library: {error}")).ok()?;
        let media = Media::load().inspect_err(|error| log::error!("No media library: {error}")).ok()?;
        // SAFETY: has no conditions.
        let manager = unsafe { (camera.ACameraManager_create)() };
        (!manager.is_null()).then_some(Self { camera, media, manager })
    }
    fn characteristics(&self, id: &CStr) -> Option<Characteristics<'_>> {
        // SAFETY: the manager is there as long as `self`.
        let metadata = made("ACameraManager_getCameraCharacteristics", |out| unsafe {
            (self.camera.ACameraManager_getCameraCharacteristics)(self.manager, id.as_ptr(), out)
        })?;
        Some(Characteristics(self, metadata))
    }
}

/// The cameras of the phone. A device without the libraries has none.
#[derive(Default)]
pub struct NdkCameras(Mutex<Option<Arc<System>>>);

impl NdkCameras {
    fn system(&self) -> Option<Arc<System>> {
        let mut system = self.0.lock();
        if system.is_none() {
            *system = System::load().map(Arc::new);
        }
        system.clone()
    }
}

impl DeviceCameras for NdkCameras {
    fn list(&self) -> Result<Vec<CameraInfo>, i32> {
        let Some(system) = self.system() else { return Ok(Vec::new()) };
        let mut list = null_mut();
        // SAFETY: the list is read before it is deleted, and its strings are copied.
        unsafe {
            let status = (system.camera.ACameraManager_getCameraIdList)(system.manager, &mut list);
            if status != 0 || list.is_null() {
                return Err(status);
            }
            let ids = (0..usize::try_from((*list).count).unwrap_or(0)).map(|i| CStr::from_ptr(*(*list).ids.add(i)));
            let cameras = ids
                .map(|id| CameraInfo {
                    id: id.to_string_lossy().into_owned(),
                    facing: system.characteristics(id).and_then(|c| c.facing()).unwrap_or(Facing::External),
                })
                .collect();
            (system.camera.ACameraManager_deleteCameraIdList)(list);
            Ok(cameras)
        }
    }

    fn open(&self, id: &str, stop: &AtomicBool) -> Option<Box<dyn OpenCamera>> {
        let id = CString::new(id).ok()?;
        let mut session = CaptureSession::new(self.system()?);
        session.start(&id)?;
        session.wait(stop)?;
        Some(Box::new(session))
    }
}

/// What the callbacks of the camera and the image reader write to, on threads of the NDK.
struct Shared {
    system: Arc<System>,
    size: Mutex<(i32, i32)>,
    latest: Mutex<Option<Arc<Frame>>>,
    /// A frame is there, or none will come.
    changed: Condvar,
    disconnected: AtomicBool,
    failed: AtomicBool,
}

/// An open camera. The pointers are null for what is not made yet.
struct CaptureSession {
    /// Not a `Box`, which would claim it for itself while callbacks use it.
    shared: Arc<Shared>,
    /// The NDK keeps pointers to them.
    device_callbacks: Box<DeviceCallbacks>,
    session_callbacks: Box<SessionCallbacks>,
    device: Handle,
    reader: Handle,
    outputs: Handle,
    output: Handle,
    target: Handle,
    request: Handle,
    session: Handle,
    orientation: i32,
    front: bool,
}
// SAFETY: the handles may be used from any thread, by one at a time, and `Shared` is made for several.
unsafe impl Send for CaptureSession {}

unsafe extern "C" fn on_disconnected(context: *mut c_void, _: Handle) {
    log::warn!("Camera device disconnected");
    // SAFETY: the context of all callbacks is the `Shared` of a `CaptureSession`, which outlives the device.
    let shared = unsafe { &*context.cast::<Shared>() };
    shared.disconnected.store(true, Ordering::Relaxed);
    shared.wake();
}
unsafe extern "C" fn on_error(context: *mut c_void, _: Handle, error: c_int) {
    log::error!("Camera device error {error}");
    // SAFETY: as above.
    let shared = unsafe { &*context.cast::<Shared>() };
    shared.failed.store(true, Ordering::Relaxed);
    shared.wake();
}
unsafe extern "C" fn on_image(context: *mut c_void, reader: Handle) {
    // SAFETY: as above, and the reader is the one that calls.
    unsafe { (*context.cast::<Shared>()).take_image(reader) };
}
/// The NDK wants these, and nothing has to be done.
unsafe extern "C" fn ignore(_: *mut c_void, _: Handle) {}

impl Shared {
    fn wake(&self) {
        // With the lock, or it could come between the look of a waiting thread and its sleep.
        let _latest = self.latest.lock();
        self.changed.notify_all();
    }

    /// # Safety
    /// `reader` is an `AImageReader`.
    unsafe fn take_image(&self, reader: Handle) -> Option<()> {
        let media = &self.system.media;
        // SAFETY: the planes are copied before the image is given back.
        unsafe {
            let image =
                made("AImageReader_acquireLatestImage", |out| (media.AImageReader_acquireLatestImage)(reader, out))?;
            let frame = self.copy(image);
            (media.AImage_delete)(image);
            *self.latest.lock() = Some(Arc::new(frame?));
            self.changed.notify_all();
        }
        Some(())
    }
    /// # Safety
    /// `image` is an `AImage`.
    unsafe fn copy(&self, image: Handle) -> Option<Frame> {
        let media = &self.system.media;
        let (width, height) = *self.size.lock();
        let mut frame = Frame { width: width as usize, height: height as usize, ..Frame::default() };
        // SAFETY: the NDK gives a pointer to as many bytes as it says.
        unsafe {
            for plane in 0..3 {
                let (mut data, mut length, mut stride) = (null_mut(), 0, 0);
                let index = plane as c_int;
                check("AImage_getPlaneData", (media.AImage_getPlaneData)(image, index, &mut data, &mut length))?;
                check("AImage_getPlaneRowStride", (media.AImage_getPlaneRowStride)(image, index, &mut stride))?;
                if data.is_null() {
                    return None;
                }
                frame.planes[plane] = std::slice::from_raw_parts(data, usize::try_from(length).ok()?).to_vec();
                frame.row_stride[plane] = usize::try_from(stride).ok()?;
            }
            let mut step = 0;
            check("AImage_getPlanePixelStride", (media.AImage_getPlanePixelStride)(image, 1, &mut step))?;
            frame.chroma_step = usize::try_from(step).ok()?;
        }
        Some(frame)
    }
}

impl CaptureSession {
    fn new(system: Arc<System>) -> Self {
        let shared = Arc::new(Shared {
            system,
            size: Mutex::default(),
            latest: Mutex::default(),
            changed: Condvar::new(),
            disconnected: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });
        let context = Arc::as_ptr(&shared).cast_mut().cast();
        Self {
            shared,
            device_callbacks: Box::new(DeviceCallbacks { context, disconnected: on_disconnected, error: on_error }),
            session_callbacks: Box::new(SessionCallbacks {
                context: null_mut(),
                closed: ignore,
                ready: ignore,
                active: ignore,
            }),
            device: null_mut(),
            reader: null_mut(),
            outputs: null_mut(),
            output: null_mut(),
            target: null_mut(),
            request: null_mut(),
            session: null_mut(),
            orientation: 0,
            front: false,
        }
    }

    /// Opens the camera and has it take pictures. On `None` the drop closes what was made.
    fn start(&mut self, id: &CStr) -> Option<()> {
        let system = self.shared.system.clone();
        let (camera, media) = (&system.camera, &system.media);
        let context: *mut c_void = self.device_callbacks.context;
        // SAFETY: each handle was made by the call before it, and what the NDK keeps a pointer to lives in boxes until the
        // drop has closed everything.
        unsafe {
            self.device = made("ACameraManager_openCamera", |out| {
                (camera.ACameraManager_openCamera)(system.manager, id.as_ptr(), &mut *self.device_callbacks, out)
            })?;

            let characteristics = system.characteristics(id)?;
            // Format, width, height, and whether it is one for pictures that go in.
            let streams = characteristics.get::<i32>(STREAM_CONFIGURATIONS).as_chunks::<4>().0.iter();
            let sizes = streams.filter(|s| s[3] & 1 == 0 && s[0] == FORMAT_YUV_420_888).map(|s| (s[1], s[2]));
            let Some((width, height)) = choose_size(sizes) else {
                log::error!("Device does not support any YUV output format");
                return None;
            };
            self.orientation = *characteristics.get::<i32>(ORIENTATION).first()?;
            self.front = characteristics.facing()? == Facing::Front;
            *self.shared.size.lock() = (width, height);

            self.reader =
                made("AImageReader_new", |out| (media.AImageReader_new)(width, height, FORMAT_YUV_420_888, 4, out))?;
            // The reader copies the listener.
            let mut listener = ImageListener { context, available: on_image };
            let status = (media.AImageReader_setImageListener)(self.reader, &mut listener);
            check("AImageReader_setImageListener", status)?;
            // Belongs to the reader, which goes after everything that uses it.
            let window = made("AImageReader_getWindow", |out| (media.AImageReader_getWindow)(self.reader, out))?;

            self.output =
                made("ACaptureSessionOutput_create", |out| (camera.ACaptureSessionOutput_create)(window, out))?;
            self.outputs = made("ACaptureSessionOutputContainer_create", |out| {
                (camera.ACaptureSessionOutputContainer_create)(out)
            })?;
            let status = (camera.ACaptureSessionOutputContainer_add)(self.outputs, self.output);
            check("ACaptureSessionOutputContainer_add", status)?;
            self.session = made("ACameraDevice_createCaptureSession", |out| {
                (camera.ACameraDevice_createCaptureSession)(self.device, self.outputs, &*self.session_callbacks, out)
            })?;

            self.request = made("ACameraDevice_createCaptureRequest", |out| {
                (camera.ACameraDevice_createCaptureRequest)(self.device, TEMPLATE_PREVIEW, out)
            })?;
            self.target = made("ACameraOutputTarget_create", |out| (camera.ACameraOutputTarget_create)(window, out))?;
            check("ACaptureRequest_addTarget", (camera.ACaptureRequest_addTarget)(self.request, self.target))?;
            let mut requests = [self.request];
            let status = (camera.ACameraCaptureSession_setRepeatingRequest)(
                self.session,
                null_mut(),
                1,
                requests.as_mut_ptr(),
                null_mut(),
            );
            check("ACameraCaptureSession_setRepeatingRequest", status)
        }
    }

    /// Until the first picture comes. The C++ waits for ever if the camera fails before.
    fn wait(&self, stop: &AtomicBool) -> Option<()> {
        let mut latest = self.shared.latest.lock();
        while latest.is_none() {
            let ends = [stop, &self.shared.failed, &self.shared.disconnected];
            if ends.iter().any(|end| end.load(Ordering::Relaxed)) {
                return None;
            }
            // `stop` wakes nobody up.
            self.shared.changed.wait_for(&mut latest, Duration::from_millis(100));
        }
        Some(())
    }
}

impl OpenCamera for CaptureSession {
    fn frame(&self) -> Arc<Frame> {
        self.shared.latest.lock().clone().unwrap_or_default()
    }
    fn mounting(&self) -> (i32, bool) {
        (self.orientation, self.front)
    }
    fn is_disconnected(&self) -> bool {
        // After an error the camera gives nothing more, either.
        self.shared.disconnected.load(Ordering::Relaxed) || self.shared.failed.load(Ordering::Relaxed)
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        let (camera, media) = (&self.shared.system.camera, &self.shared.system.media);
        // SAFETY: each handle is null or was made in `start`, and is not used after this. The session goes first, and the
        // window of the reader after all that draws into it.
        unsafe {
            let free = |handle: Handle, function: unsafe extern "C" fn(Handle)| {
                if !handle.is_null() {
                    function(handle);
                }
            };
            free(self.session, camera.ACameraCaptureSession_close);
            free(self.request, camera.ACaptureRequest_free);
            free(self.target, camera.ACameraOutputTarget_free);
            free(self.output, camera.ACaptureSessionOutput_free);
            free(self.outputs, camera.ACaptureSessionOutputContainer_free);
            if !self.device.is_null() {
                (camera.ACameraDevice_close)(self.device);
            }
            free(self.reader, media.AImageReader_delete);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::OutputFormat;

    #[test]
    #[ignore = "needs a device with a camera, and the permission to use it"]
    fn cameras_of_the_device() {
        let cameras = NdkCameras::default();
        let list = cameras.list().unwrap();
        println!("{list:?}");
        for camera in &list {
            // The second time shows that the first one was closed.
            for _ in 0..2 {
                let open = cameras.open(&camera.id, &AtomicBool::new(false)).unwrap();
                let (frame, (orientation, front)) = (open.frame(), open.mounting());
                println!("{}: {}x{}, {orientation} degrees", camera.id, frame.width, frame.height);
                assert_eq!(front, camera.facing == Facing::Front);
                let picture = frame.convert(orientation as u32, 640, 480, OutputFormat::Rgb565).unwrap();
                println!("the first pixel is {:04x}", picture[0]);
            }
        }
        assert!(!list.is_empty());
    }
}
