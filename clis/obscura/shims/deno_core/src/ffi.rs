//! shim.cpp's C ABI. `H` is a handle: an index into the shim's value stack.
use std::ffi::{c_char, c_void};

pub type H = u32;

extern "C" {
    pub fn smc_init(heap_mb: u32) -> bool;
    pub fn smc_free(p: *mut c_void);
    pub fn smc_top() -> u32;
    pub fn smc_truncate(top: u32);
    pub fn smc_global_new(h: H) -> u32;
    pub fn smc_global_get(g: u32) -> H;
    pub fn smc_global_drop(g: u32);
    pub fn smc_global_same(a: u32, b: u32) -> bool;
    pub fn smc_global_is(g: u32, h: H) -> bool;
    pub fn smc_new_context() -> H;
    pub fn smc_enter(global: H) -> *mut c_void;
    pub fn smc_leave(old: *mut c_void);
    pub fn smc_current_global() -> H;
    pub fn smc_global_of(object: H) -> H;
    pub fn smc_caller_global() -> H;
    pub fn smc_slot_set(global: H, slot: u32, value: H);
    pub fn smc_slot_get(global: H, slot: u32) -> H;
    pub fn smc_define(object: H, key: H, value: H) -> bool;
    pub fn smc_undefined() -> H;
    pub fn smc_null() -> H;
    pub fn smc_bool(b: bool) -> H;
    pub fn smc_number(d: f64) -> H;
    pub fn smc_string(utf8: *const c_char, len: usize) -> H;
    pub fn smc_object() -> H;
    pub fn smc_array(len: u32) -> H;
    pub fn smc_uint8array(data: *const u8, len: usize) -> H;
    pub fn smc_function(name: *const c_char, nargs: u32, data: *mut c_void) -> H;
    pub fn smc_private(name: *const c_char, len: usize) -> H;
    pub fn smc_private_get(map: H, object: H) -> H;
    pub fn smc_private_set(map: H, object: H, value: H) -> bool;
    pub fn smc_kind(h: H) -> u32;
    pub fn smc_is_array(h: H) -> bool;
    pub fn smc_is_promise(h: H) -> bool;
    pub fn smc_class(h: H) -> u32;
    pub fn smc_serialize(h: H, out: *mut *mut u8, len: *mut usize) -> bool;
    pub fn smc_deserialize(bytes: *const u8, len: usize) -> H;
    pub fn smc_same(a: H, b: H) -> bool;
    pub fn smc_strict_equals(a: H, b: H) -> bool;
    pub fn smc_to_bool(h: H) -> bool;
    pub fn smc_to_number(h: H, out: *mut f64) -> bool;
    pub fn smc_to_utf8(h: H, out: *mut *mut c_char, len: *mut usize) -> bool;
    pub fn smc_buffer(h: H, data: *mut *mut u8, len: *mut usize) -> bool;
    pub fn smc_array_length(h: H, len: *mut u32) -> bool;
    pub fn smc_get(object: H, key: H) -> H;
    pub fn smc_set(object: H, key: H, value: H) -> bool;
    pub fn smc_has(object: H, key: H) -> u32;
    pub fn smc_delete(object: H, key: H) -> bool;
    pub fn smc_get_index(object: H, index: u32) -> H;
    pub fn smc_set_index(object: H, index: u32, value: H) -> bool;
    pub fn smc_own_keys(object: H) -> H;
    pub fn smc_call(function: H, receiver: H, argv: *const H, argc: u32) -> H;
    pub fn smc_exception_pending() -> bool;
    pub fn smc_exception_take() -> H;
    pub fn smc_exception_clear();
    pub fn smc_throw(h: H);
    pub fn smc_new_error(kind: u32, message: H) -> H;
    pub fn smc_compile(
        src: *const c_char,
        len: usize,
        url: *const c_char,
        line: u32,
        cached: *const u8,
        cached_len: usize,
        slot: i32,
    ) -> H;
    pub fn smc_run(script: H) -> H;
    pub fn smc_compile_module(
        src: *const c_char,
        len: usize,
        url: *const c_char,
        cached: *const u8,
        cached_len: usize,
        slot: i32,
    ) -> H;
    pub fn smc_cache_encode(slot: u32, out: *mut *const u8, out_len: *mut usize) -> bool;
    pub fn smc_module_load(module: H) -> H;
    pub fn smc_module_finish(pending: u32, module: H) -> bool;
    pub fn smc_module_fail(pending: u32, error: H) -> bool;
    pub fn smc_module_link(module: H) -> bool;
    pub fn smc_module_evaluate(module: H) -> H;
    pub fn smc_module_namespace(module: H) -> H;
    pub fn smc_promise_new() -> H;
    pub fn smc_promise_settle(promise: H, value: H, reject: bool) -> bool;
    pub fn smc_promise_state(promise: H) -> u32;
    pub fn smc_promise_result(promise: H) -> H;
    pub fn smc_run_jobs();
    pub fn smc_json_parse(utf8: *const c_char, len: usize) -> H;
    pub fn smc_json_stringify(h: H, out: *mut *mut c_char, len: *mut usize) -> bool;
    pub fn smc_gc();
    pub fn smc_heap_bytes() -> usize;
}

/// ToString(h) as a Rust string; `None` when the conversion threw.
pub fn to_string(h: H) -> Option<String> {
    let (mut out, mut len) = (std::ptr::null_mut(), 0usize);
    // SAFETY: the shim writes a malloc'd buffer of `len` bytes on success.
    unsafe {
        if !smc_to_utf8(h, &mut out, &mut len) {
            return None;
        }
        let s = String::from_utf8_lossy(std::slice::from_raw_parts(out as *const u8, len)).into_owned();
        smc_free(out as *mut c_void);
        Some(s)
    }
}

pub fn string(s: &str) -> H {
    // SAFETY: the shim copies `len` bytes.
    unsafe { smc_string(s.as_ptr() as *const c_char, s.len()) }
}
