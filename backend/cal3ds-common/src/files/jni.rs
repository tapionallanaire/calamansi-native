// SPDX-License-Identifier: GPL-3.0-or-later
//! `AndroidUtils`: storage access of Android through static functions of a Java class.
//!
//! The interface of JNI is a table of functions with fixed places, so the few that are needed are called by number and
//! this crate needs no JNI library. The numbers are those of the NDK's `jni.h`; a test on the PC runs a made-up table.

use super::StorageProvider;
use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io;
use std::ptr::null_mut;

type Ref = *mut c_void;

mod number {
    pub const EXCEPTION_CLEAR: usize = 17;
    pub const NEW_GLOBAL_REF: usize = 21;
    pub const DELETE_LOCAL_REF: usize = 23;
    pub const GET_STATIC_METHOD_ID: usize = 113;
    pub const CALL_STATIC_OBJECT_METHOD_A: usize = 116;
    pub const CALL_STATIC_BOOLEAN_METHOD_A: usize = 119;
    pub const CALL_STATIC_INT_METHOD_A: usize = 131;
    pub const CALL_STATIC_LONG_METHOD_A: usize = 134;
    pub const NEW_STRING: usize = 163;
    pub const GET_STRING_LENGTH: usize = 164;
    pub const GET_ARRAY_LENGTH: usize = 171;
    pub const GET_OBJECT_ARRAY_ELEMENT: usize = 173;
    pub const GET_JAVA_VM: usize = 219;
    pub const GET_STRING_REGION: usize = 220;
    pub const EXCEPTION_CHECK: usize = 228;
    // Of the virtual machine's own table.
    pub const ATTACH_CURRENT_THREAD: usize = 4;
    pub const DETACH_CURRENT_THREAD: usize = 5;
    pub const GET_ENV: usize = 6;
}
const VERSION_1_6: i32 = 0x0001_0006;
const DETACHED: i32 = -2;

/// Calls function `$number` of the table that `$object` points to. The function gets `$object` first.
macro_rules! call {
    ($object:expr, $number:expr, ($($value:expr => $type:ty),*) -> $result:ty) => {{
        let object: Ref = $object;
        let table = *object.cast::<*const *const c_void>();
        let function: extern "system" fn(Ref $(, $type)*) -> $result = std::mem::transmute(*table.add($number));
        function(object $(, $value)*)
    }};
}

/// A thread that this file made known to Java, until it ends.
struct Thread {
    vm: Ref,
    env: Ref,
}
impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: this thread was attached to this machine by `env_of`.
        unsafe { call!(self.vm, number::DETACH_CURRENT_THREAD, () -> i32) };
    }
}
/// The `JNIEnv` of this thread. One that somebody else attached is asked for each time: who attached it may detach it, and
/// then the old one points nowhere.
fn env_of(vm: Ref) -> io::Result<Ref> {
    thread_local!(static THREAD: RefCell<Option<Thread>> = const { RefCell::new(None) });
    THREAD.with_borrow_mut(|thread| {
        if let Some(thread) = thread.as_ref().filter(|thread| thread.vm == vm) {
            return Ok(thread.env);
        }
        let mut env: Ref = null_mut();
        // SAFETY: `vm` comes from `GetJavaVM`, and `env` lives through the calls.
        let (status, attached) = unsafe {
            match call!(vm, number::GET_ENV, (&raw mut env => *mut Ref, VERSION_1_6 => i32) -> i32) {
                DETACHED => {
                    let (env, none) = (&raw mut env, null_mut());
                    (call!(vm, number::ATTACH_CURRENT_THREAD, (env => *mut Ref, none => Ref) -> i32), true)
                }
                status => (status, false),
            }
        };
        if status != 0 || env.is_null() {
            return Err(io::Error::other(format!("no Java on this thread: {status}")));
        }
        if attached {
            *thread = Some(Thread { vm, env });
        }
        Ok(env)
    })
}

/// A reference that ends here and not when the thread returns to Java, which a thread of the emulator never does. The
/// C++ leaked them, and Android ends the app when a thread has too many.
struct Local {
    env: Ref,
    object: Ref,
}
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: a local reference of this thread, or null.
        unsafe { call!(self.env, number::DELETE_LOCAL_REF, (self.object => Ref) -> ()) };
    }
}

fn check(env: Ref) -> io::Result<()> {
    // SAFETY: `env` is of this thread.
    unsafe {
        if call!(env, number::EXCEPTION_CHECK, () -> u8) == 0 {
            return Ok(());
        }
        call!(env, number::EXCEPTION_CLEAR, () -> ());
    }
    Err(io::Error::other("the storage access of the app failed"))
}
/// In UTF-16: the UTF-8 of JNI is not the usual one.
fn new_string(env: Ref, text: &str) -> io::Result<Local> {
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `units` lives through the call.
    let object =
        unsafe { call!(env, number::NEW_STRING, (units.as_ptr() => *const u16, units.len() as i32 => i32) -> Ref) };
    check(env)?;
    Ok(Local { env, object })
}
fn text_of(string: &Local) -> io::Result<String> {
    if string.object.is_null() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let (env, object) = (string.env, string.object);
    // SAFETY: a string of this thread. `units` has as many places as it has.
    let units = unsafe {
        let len = call!(env, number::GET_STRING_LENGTH, (object => Ref) -> i32);
        let mut units = vec![0u16; len as usize];
        call!(env, number::GET_STRING_REGION, (object => Ref, 0 => i32, len => i32, units.as_mut_ptr() => *mut u16) -> ());
        units
    };
    check(env)?;
    Ok(String::from_utf16_lossy(&units))
}

/// What a function gives back.
#[derive(Clone, Copy)]
enum Function {
    Boolean,
    Int,
    Long,
}

/// The storage functions of `NativeLibrary`, the Java class of the C++ emulator, under the same names. A function that
/// the class does not have is an error where it is needed.
pub struct JavaStorage {
    vm: Ref,
    class: Ref,
    everything: bool,
}
// SAFETY: the machine and a global reference are for all threads. The rest is made anew for each thread.
unsafe impl Send for JavaStorage {}
// SAFETY: as above.
unsafe impl Sync for JavaStorage {}

impl JavaStorage {
    /// In the `googlePlay` flavour (`getBuildFlavor`) an app may not open files by their path, so this handles every
    /// path, below the folder that the user chose. In another one, or without the function, only `content://`.
    ///
    /// # Safety
    ///
    /// `env` is the `JNIEnv *` of this thread and `class` a reference to a class.
    pub unsafe fn new(env: *mut c_void, class: *mut c_void) -> io::Result<Self> {
        let mut vm: Ref = null_mut();
        // SAFETY: as the caller promises.
        let class = unsafe {
            call!(env, number::GET_JAVA_VM, (&raw mut vm => *mut Ref) -> i32);
            call!(env, number::NEW_GLOBAL_REF, (class => Ref) -> Ref)
        };
        if vm.is_null() || class.is_null() {
            return Err(io::Error::other("no Java"));
        }
        // The class stays for good, like the provider.
        let mut storage = Self { vm, class, everything: false };
        storage.everything = storage.text(c"getBuildFlavor").is_ok_and(|flavor| flavor == "googlePlay");
        Ok(storage)
    }
    /// The folder that the user chose, as a path of the host. Not in the `googlePlay` flavour: there it is `/`.
    pub fn user_directory(&self) -> io::Result<String> {
        self.text(c"getUserDirectory").and_then(|path| match path.is_empty() {
            true => Err(io::ErrorKind::NotFound.into()),
            false => Ok(path),
        })
    }

    fn method(&self, env: Ref, name: &CStr, signature: &CStr) -> io::Result<Ref> {
        // SAFETY: a class and two C strings that live through the call.
        let method = unsafe {
            let (name, signature) = (name.as_ptr(), signature.as_ptr());
            call!(env, number::GET_STATIC_METHOD_ID, (self.class => Ref, name => *const _, signature => *const _) -> Ref)
        };
        let found = check(env);
        if found.is_err() || method.is_null() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!("the app has no {name:?}")));
        }
        Ok(method)
    }
    fn object(&self, name: &CStr, signature: &CStr, text: Option<&str>) -> io::Result<Local> {
        let env = env_of(self.vm)?;
        let method = self.method(env, name, signature)?;
        let text = text.map(|text| new_string(env, text)).transpose()?;
        // A `jvalue` is 8 bytes. Android is little endian, so a reference of 32 bits is at its start.
        let value = [text.as_ref().map_or(0, |text| text.object as u64)];
        // SAFETY: the method has this signature, and `value` its arguments.
        let object = unsafe {
            let value = value.as_ptr();
            call!(env, number::CALL_STATIC_OBJECT_METHOD_A, (self.class => Ref, method => Ref, value => *const u64) -> Ref)
        };
        let object = Local { env, object };
        check(env)?;
        Ok(object)
    }
    fn text(&self, name: &CStr) -> io::Result<String> {
        text_of(&self.object(name, c"()Ljava/lang/String;", None)?)
    }
    /// A function whose arguments are all strings.
    fn number(&self, name: &CStr, signature: &CStr, result: Function, texts: &[&str]) -> io::Result<i64> {
        let env = env_of(self.vm)?;
        let method = self.method(env, name, signature)?;
        let texts = texts.iter().map(|text| new_string(env, text)).collect::<io::Result<Vec<_>>>()?;
        let values: Vec<u64> = texts.iter().map(|text| text.object as u64).collect();
        let (class, values) = (self.class, values.as_ptr());
        // SAFETY: the method has this signature, and `values`, which lives through the call, its arguments.
        let result = unsafe {
            match result {
                Function::Boolean => {
                    let number = number::CALL_STATIC_BOOLEAN_METHOD_A;
                    (call!(env, number, (class => Ref, method => Ref, values => *const u64) -> u8) != 0) as i64
                }
                Function::Int => {
                    let number = number::CALL_STATIC_INT_METHOD_A;
                    call!(env, number, (class => Ref, method => Ref, values => *const u64) -> i32) as i64
                }
                Function::Long => {
                    let number = number::CALL_STATIC_LONG_METHOD_A;
                    call!(env, number, (class => Ref, method => Ref, values => *const u64) -> i64)
                }
            }
        };
        check(env)?;
        Ok(result)
    }
    fn ask(&self, name: &CStr, path: &str) -> bool {
        self.number(name, c"(Ljava/lang/String;)Z", Function::Boolean, &[path]).unwrap_or_else(|error| {
            log::error!("{name:?} of {path}: {error}");
            0
        }) != 0
    }
    fn act(&self, name: &CStr, texts: &[&str]) -> io::Result<()> {
        let signature = match texts.len() {
            1 => c"(Ljava/lang/String;)Z",
            2 => c"(Ljava/lang/String;Ljava/lang/String;)Z",
            _ => c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
        };
        match self.number(name, signature, Function::Boolean, texts)? {
            0 => Err(io::Error::other(format!("the app could not {name:?} {texts:?}"))),
            _ => Ok(()),
        }
    }
}

impl StorageProvider for JavaStorage {
    fn handles(&self, path: &str) -> bool {
        self.everything || path.starts_with("content://")
    }
    fn open(&self, path: &str, write: bool) -> io::Result<File> {
        self.open_mode(path, if write { "rw" } else { "r" })
    }
    fn open_mode(&self, path: &str, mode: &str) -> io::Result<File> {
        let signature = c"(Ljava/lang/String;Ljava/lang/String;)I";
        let descriptor = self.number(c"openContentUri", signature, Function::Int, &[path, mode])?;
        if descriptor < 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        #[cfg(unix)]
        // SAFETY: the app detached it for us.
        return Ok(unsafe { std::os::fd::FromRawFd::from_raw_fd(descriptor as i32) });
        #[cfg(not(unix))]
        Err(io::ErrorKind::Unsupported.into())
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let names = self.object(c"getFilesName", c"(Ljava/lang/String;)[Ljava/lang/String;", Some(path))?;
        let (env, array) = (names.env, names.object);
        if array.is_null() {
            return Err(io::ErrorKind::NotFound.into());
        }
        // SAFETY: an array of this thread.
        let len = unsafe { call!(env, number::GET_ARRAY_LENGTH, (array => Ref) -> i32) };
        let name = |at| {
            // SAFETY: an array of this thread, and `at` is inside.
            let object = unsafe { call!(env, number::GET_OBJECT_ARRAY_ELEMENT, (array => Ref, at => i32) -> Ref) };
            text_of(&Local { env, object })
        };
        (0..len).map(name).collect()
    }
    fn exists(&self, path: &str) -> bool {
        self.ask(c"fileExists", path)
    }
    fn is_dir(&self, path: &str) -> bool {
        self.ask(c"isDirectory", path)
    }
    fn size(&self, path: &str) -> io::Result<u64> {
        Ok(self.number(c"getSize", c"(Ljava/lang/String;)J", Function::Long, &[path])?.max(0) as u64)
    }
    fn create_file(&self, folder: &str, name: &str) -> io::Result<()> {
        self.act(c"createFile", &[folder, name])
    }
    fn create_dir(&self, folder: &str, name: &str) -> io::Result<()> {
        self.act(c"createDir", &[folder, name])
    }
    fn delete(&self, path: &str) -> io::Result<()> {
        self.act(c"deleteDocument", &[path])
    }
    fn rename(&self, path: &str, name: &str) -> io::Result<()> {
        self.act(c"renameFile", &[path, name])
    }
    fn move_to(&self, name: &str, from_folder: &str, to_folder: &str) -> io::Result<()> {
        self.act(c"moveFile", &[name, from_folder, to_folder])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{LazyLock, Mutex};

    // A made-up Java. References are boxes; what was called goes to `CALLS`.
    #[derive(Debug)]
    enum Object {
        Class,
        Text(Vec<u16>),
        Texts(Vec<&'static str>),
        Method(String),
    }
    static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LOCALS: AtomicU32 = AtomicU32::new(0);
    static ATTACHED: AtomicU32 = AtomicU32::new(0);
    static EXCEPTION: Mutex<bool> = Mutex::new(false);
    thread_local!(static KNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

    static ENV: LazyLock<&[usize; 233]> = LazyLock::new(|| {
        let mut table = [0; 233];
        table[number::EXCEPTION_CLEAR] = exception_clear as *const () as usize;
        table[number::NEW_GLOBAL_REF] = new_global_ref as *const () as usize;
        table[number::DELETE_LOCAL_REF] = delete_local_ref as *const () as usize;
        table[number::GET_STATIC_METHOD_ID] = get_static_method_id as *const () as usize;
        table[number::CALL_STATIC_OBJECT_METHOD_A] = call_object as *const () as usize;
        table[number::CALL_STATIC_BOOLEAN_METHOD_A] = call_boolean as *const () as usize;
        table[number::CALL_STATIC_INT_METHOD_A] = call_int as *const () as usize;
        table[number::CALL_STATIC_LONG_METHOD_A] = call_long as *const () as usize;
        table[number::NEW_STRING] = new_text as *const () as usize;
        table[number::GET_STRING_LENGTH] = text_length as *const () as usize;
        table[number::GET_STRING_REGION] = text_region as *const () as usize;
        table[number::GET_ARRAY_LENGTH] = array_length as *const () as usize;
        table[number::GET_OBJECT_ARRAY_ELEMENT] = array_element as *const () as usize;
        table[number::GET_JAVA_VM] = get_java_vm as *const () as usize;
        table[number::EXCEPTION_CHECK] = exception_check as *const () as usize;
        Box::leak(Box::new(table))
    });
    static VM: LazyLock<&[usize; 233]> = LazyLock::new(|| {
        let mut table = [0; 233];
        table[number::ATTACH_CURRENT_THREAD] = attach as *const () as usize;
        table[number::DETACH_CURRENT_THREAD] = detach as *const () as usize;
        table[number::GET_ENV] = get_env as *const () as usize;
        Box::leak(Box::new(table))
    });
    fn env() -> Ref {
        (&raw const *ENV).cast_mut().cast()
    }

    fn local(object: Object) -> Ref {
        LOCALS.fetch_add(1, Ordering::Relaxed);
        Box::into_raw(Box::new(object)).cast()
    }
    fn object<'a>(object: Ref) -> &'a Object {
        // SAFETY: made by `local` and not deleted yet.
        unsafe { &*object.cast() }
    }
    fn text(units: Ref) -> String {
        match object(units) {
            Object::Text(units) => String::from_utf16(units).unwrap(),
            other => panic!("{other:?} is no text"),
        }
    }
    fn called(method: Ref, values: *const u64) -> String {
        let Object::Method(method) = object(method) else { panic!() };
        let (name, signature) = method.split_once('(').unwrap();
        let count = signature.split(')').next().unwrap().matches(';').count();
        // SAFETY: as many arguments as the signature says.
        let texts: Vec<_> = (0..count).map(|at| text(unsafe { *values.add(at) } as Ref)).collect();
        let call = format!("{name}({})", texts.join(", "));
        CALLS.lock().unwrap().push(call.clone());
        call
    }

    extern "system" fn exception_check(_: Ref) -> u8 {
        *EXCEPTION.lock().unwrap() as u8
    }
    extern "system" fn exception_clear(_: Ref) {
        *EXCEPTION.lock().unwrap() = false;
    }
    extern "system" fn new_global_ref(_: Ref, _: Ref) -> Ref {
        Box::into_raw(Box::new(Object::Class)).cast()
    }
    extern "system" fn delete_local_ref(_: Ref, object: Ref) {
        if !object.is_null() {
            LOCALS.fetch_sub(1, Ordering::Relaxed);
            // SAFETY: made by `local`, and this is its end.
            drop(unsafe { Box::from_raw(object.cast::<Object>()) });
        }
    }
    extern "system" fn get_static_method_id(_: Ref, class: Ref, name: *const i8, signature: *const i8) -> Ref {
        assert!(matches!(object(class), Object::Class));
        // SAFETY: C strings of the caller.
        let (name, signature) = unsafe { (CStr::from_ptr(name.cast()), CStr::from_ptr(signature.cast())) };
        if name == c"deleteDocument" {
            *EXCEPTION.lock().unwrap() = true;
            return null_mut();
        }
        let method = format!("{}{}", name.to_str().unwrap(), signature.to_str().unwrap());
        Box::into_raw(Box::new(Object::Method(method))).cast()
    }
    extern "system" fn call_object(_: Ref, _: Ref, method: Ref, values: *const u64) -> Ref {
        match called(method, values).as_str() {
            "getBuildFlavor()" => local(Object::Text("googlePlay".encode_utf16().collect())),
            "getUserDirectory()" => null_mut(),
            "getFilesName(/sdmc)" => local(Object::Texts(vec!["Nintendo 3DS", "\u{1F600}.bin"])),
            other => panic!("{other}"),
        }
    }
    extern "system" fn call_boolean(_: Ref, _: Ref, method: Ref, values: *const u64) -> u8 {
        let call = called(method, values);
        *EXCEPTION.lock().unwrap() = call.contains("throws");
        !call.contains("missing") as u8
    }
    extern "system" fn call_int(_: Ref, _: Ref, method: Ref, values: *const u64) -> i32 {
        called(method, values);
        -1
    }
    extern "system" fn call_long(_: Ref, _: Ref, method: Ref, values: *const u64) -> i64 {
        called(method, values);
        5 << 32
    }
    extern "system" fn new_text(_: Ref, units: *const u16, len: i32) -> Ref {
        // SAFETY: the caller's string.
        local(Object::Text(unsafe { std::slice::from_raw_parts(units, len as usize) }.to_vec()))
    }
    extern "system" fn text_length(_: Ref, text: Ref) -> i32 {
        let Object::Text(units) = object(text) else { panic!() };
        units.len() as i32
    }
    extern "system" fn text_region(_: Ref, text: Ref, start: i32, len: i32, out: *mut u16) {
        let Object::Text(units) = object(text) else { panic!() };
        let units = &units[start as usize..][..len as usize];
        // SAFETY: the caller has room for `len`.
        unsafe { out.copy_from_nonoverlapping(units.as_ptr(), units.len()) };
    }
    extern "system" fn array_length(_: Ref, array: Ref) -> i32 {
        let Object::Texts(texts) = object(array) else { panic!() };
        texts.len() as i32
    }
    extern "system" fn array_element(_: Ref, array: Ref, at: i32) -> Ref {
        let Object::Texts(texts) = object(array) else { panic!() };
        local(Object::Text(texts[at as usize].encode_utf16().collect()))
    }
    extern "system" fn get_java_vm(_: Ref, vm: *mut Ref) -> i32 {
        // SAFETY: the caller's variable.
        unsafe { *vm = (&raw const *VM).cast_mut().cast() };
        0
    }
    extern "system" fn get_env(_: Ref, out: *mut Ref, version: i32) -> i32 {
        assert_eq!(version, VERSION_1_6);
        if !KNOWN.get() {
            return DETACHED;
        }
        // SAFETY: the caller's variable.
        unsafe { *out = env() };
        0
    }
    extern "system" fn attach(_: Ref, out: *mut Ref, _: Ref) -> i32 {
        ATTACHED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's variable.
        unsafe { *out = env() };
        0
    }
    extern "system" fn detach(_: Ref) -> i32 {
        ATTACHED.fetch_sub(1, Ordering::Relaxed);
        0
    }

    #[test]
    fn calls_the_java_class() {
        KNOWN.set(true);
        let class = Box::into_raw(Box::new(Object::Class)).cast();
        // SAFETY: the table above has all functions that are used.
        let storage = unsafe { JavaStorage::new(env(), class) }.unwrap();
        // This flavour may not use paths of the host.
        assert!(storage.handles("/sdmc") && storage.handles("content://a"));
        assert!(storage.user_directory().is_err());

        assert_eq!(storage.list("/sdmc").unwrap(), ["Nintendo 3DS", "\u{1F600}.bin"]);
        assert_eq!(storage.size("/a").unwrap(), 5 << 32);
        assert!(storage.exists("/\u{1F600}") && !storage.exists("/missing"));
        assert!(!storage.is_dir("/throws"));
        assert!(storage.exists("/after"), "the exception is over");
        assert!(storage.create_dir("/", "missing").is_err());
        storage.move_to("a", "/b", "/c").unwrap();
        assert_eq!(storage.delete("/a").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(storage.open_mode("/a", "rwt").unwrap_err().kind(), io::ErrorKind::NotFound);

        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(storage.exists("/thread") && storage.exists("/again"));
                assert_eq!(ATTACHED.load(Ordering::Relaxed), 1);
            });
        });
        // Somebody else had this thread attached, and it is not any more.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                KNOWN.set(true);
                assert!(storage.exists("/thread"));
                assert_eq!(ATTACHED.load(Ordering::Relaxed), 0);
                KNOWN.set(false);
                assert!(storage.exists("/thread"));
                assert_eq!(ATTACHED.load(Ordering::Relaxed), 1, "the old environment was used");
            });
        });
        let calls = CALLS.lock().unwrap();
        for call in
            ["fileExists(/\u{1F600})", "createDir(/, missing)", "moveFile(a, /b, /c)", "openContentUri(/a, rwt)"]
        {
            assert!(calls.iter().any(|made| made == call), "{call} is not in {calls:?}");
        }
        assert_eq!(LOCALS.load(Ordering::Relaxed), 0, "references are left");
    }
}
