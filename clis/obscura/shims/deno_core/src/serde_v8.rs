//! serde values to and from JavaScript, through JSON.

use std::ffi::{c_char, c_void};

use crate::ffi::*;
use crate::v8;

#[derive(Debug)]
pub struct Error(String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

pub(crate) fn from_handle<T: serde::de::DeserializeOwned>(value: H) -> Result<T, Error> {
    let (mut out, mut len) = (std::ptr::null_mut::<c_char>(), 0usize);
    // SAFETY: the shim writes a malloc'd buffer of `len` bytes, or null.
    let json = unsafe {
        if !smc_json_stringify(value, &mut out, &mut len) {
            smc_exception_clear();
            return Err(Error("value cannot be serialized".into()));
        }
        if out.is_null() {
            "null".to_string()
        } else {
            let json = String::from_utf8_lossy(std::slice::from_raw_parts(out as *const u8, len)).into_owned();
            smc_free(out as *mut c_void);
            json
        }
    };
    serde_json::from_str(&json).map_err(|error| Error(error.to_string()))
}

pub(crate) fn to_handle<T: serde::Serialize>(value: &T) -> Result<H, Error> {
    let json = serde_json::to_string(value).map_err(|error| Error(error.to_string()))?;
    // SAFETY: the shim copies the text.
    match unsafe { smc_json_parse(json.as_ptr() as *const c_char, json.len()) } {
        0 => Err(Error("value cannot be deserialized".into())),
        handle => Ok(handle),
    }
}

pub fn from_v8<'s, T: serde::de::DeserializeOwned>(
    _scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Result<T, Error> {
    from_handle(value.handle())
}

pub fn to_v8<'s, T: serde::Serialize>(
    _scope: &mut v8::PinScope<'s, '_>,
    value: T,
) -> Result<v8::Local<'s, v8::Value>, Error> {
    to_handle(&value).map(v8::Local::from_handle)
}
