//! Linux desktop Secret Service. libsecret unlocks the user's default collection
//! through the desktop session and keeps token bytes out of files and subprocesses.
use super::Credential;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::{null, null_mut};

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

#[link(name = "libsecret-1.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn secret_schema_new(name: *const c_char, flags: c_int, ...) -> *mut c_void;
    fn secret_schema_unref(schema: *mut c_void);
    fn secret_password_lookup_sync(
        schema: *const c_void,
        cancel: *mut c_void,
        error: *mut *mut GError,
        ...
    ) -> *mut c_char;
    fn secret_password_store_sync(
        schema: *const c_void,
        collection: *const c_char,
        label: *const c_char,
        password: *const c_char,
        cancel: *mut c_void,
        error: *mut *mut GError,
        ...
    ) -> c_int;
    fn secret_password_clear_sync(
        schema: *const c_void,
        cancel: *mut c_void,
        error: *mut *mut GError,
        ...
    ) -> c_int;
    fn secret_password_free(password: *mut c_char);
}

#[link(name = "libglib-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn g_error_free(error: *mut GError);
}

struct Entry {
    schema: *mut c_void,
    key: CString,
}

impl Entry {
    fn new(key: &str) -> Result<Self, String> {
        let key = CString::new(key).map_err(|_| "设备标识无效")?;
        // SECRET_SCHEMA_ATTRIBUTE_STRING is 0. Each varargs list ends in a NULL pointer.
        let schema = unsafe {
            secret_schema_new(
                c"org.lrc.PersonalDevice".as_ptr(),
                0,
                c"profile".as_ptr(),
                0 as c_int,
                null::<c_char>(),
            )
        };
        if schema.is_null() {
            return Err("无法初始化系统钥匙环".into());
        }
        Ok(Self { schema, key })
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        unsafe { secret_schema_unref(self.schema) };
    }
}

fn check(error: *mut GError) -> Result<(), String> {
    if error.is_null() {
        return Ok(());
    }
    unsafe {
        let message = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_error_free(error);
        Err(format!("无法访问系统钥匙环：{message}"))
    }
}

pub fn read(key: &str) -> Result<Option<Credential>, String> {
    let entry = Entry::new(key)?;
    let mut error = null_mut();
    unsafe {
        let value = secret_password_lookup_sync(
            entry.schema,
            null_mut(),
            &mut error,
            c"profile".as_ptr(),
            entry.key.as_ptr(),
            null::<c_char>(),
        );
        check(error)?;
        if value.is_null() {
            return Ok(None);
        }
        let result = CStr::from_ptr(value)
            .to_str()
            .map_err(|_| "保存的登录凭据损坏".to_owned())
            .and_then(Credential::decode);
        secret_password_free(value);
        result.map(Some)
    }
}

pub fn write(key: &str, login: &Credential) -> Result<(), String> {
    let entry = Entry::new(key)?;
    let value = CString::new(login.encode()).map_err(|_| "登录凭据无效")?;
    let mut error = null_mut();
    let saved = unsafe {
        secret_password_store_sync(
            entry.schema,
            null(),
            c"LRC 个人账号".as_ptr(),
            value.as_ptr(),
            null_mut(),
            &mut error,
            c"profile".as_ptr(),
            entry.key.as_ptr(),
            null::<c_char>(),
        )
    };
    check(error)?;
    if saved == 0 {
        return Err("保存系统钥匙环失败".into());
    }
    Ok(())
}

pub fn delete(key: &str) -> Result<(), String> {
    let entry = Entry::new(key)?;
    let mut error = null_mut();
    unsafe {
        secret_password_clear_sync(
            entry.schema,
            null_mut(),
            &mut error,
            c"profile".as_ptr(),
            entry.key.as_ptr(),
            null::<c_char>(),
        );
    }
    check(error)
}
