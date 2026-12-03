//! The part of rusty_v8's API obscura uses, over SpiderMonkey.
//!
//! A `Local` is an index into the shim's value stack and a handle scope
//! truncates that stack when it ends, which is V8's handle model. A `Context`
//! is a SpiderMonkey global object, and entering one enters its realm. Every
//! scope type has the same layout (`ScopeData`), so one derefs to another by a
//! pointer cast.
//!
//! An operation that throws returns `None` and leaves the exception pending:
//! a `TryCatch` reads and clears it, and otherwise it propagates when the
//! current native call returns to JavaScript.

use std::cell::Cell;
use std::ffi::{c_char, c_void, CString};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};

use crate::ffi::{self, *};

thread_local! {
    /// How many native calls from JavaScript are on the stack. At zero, an
    /// exception nobody caught is dropped when the outermost scope ends.
    pub(crate) static CALL_DEPTH: Cell<u32> = const { Cell::new(0) };
}

// --- scopes ---

const NO_TOP: u32 = u32::MAX;
const ROOT: u8 = 1;
const TRY: u8 = 2;
const RETHROWN: u8 = 4;
const REALM: u8 = 8;

#[repr(C)]
pub struct ScopeData {
    top: u32,
    flags: u8,
    realm: *mut c_void,
}

impl ScopeData {
    fn handles(flags: u8) -> Self {
        // SAFETY: reads the stack height.
        Self { top: unsafe { smc_top() }, flags, realm: std::ptr::null_mut() }
    }
}

impl Drop for ScopeData {
    fn drop(&mut self) {
        // SAFETY: undoes what this scope did, innermost first.
        unsafe {
            if self.flags & TRY != 0 && self.flags & RETHROWN == 0 {
                smc_exception_clear();
            }
            if self.flags & ROOT != 0 && CALL_DEPTH.get() == 0 {
                smc_exception_clear();
            }
            if self.flags & REALM != 0 {
                smc_leave(self.realm);
            }
            if self.top != NO_TOP {
                smc_truncate(self.top);
            }
        }
    }
}

#[repr(C)]
pub struct PinnedRef<'a, T>(ScopeData, PhantomData<(&'a (), *mut T)>);
pub struct HandleScope<'i, C = Context>(PhantomData<(&'i (), C)>);
pub type PinScope<'s, 'i, C = Context> = PinnedRef<'s, HandleScope<'i, C>>;
pub struct TryCatch<'a, 'b, P>(PhantomData<(&'a (), &'b (), P)>);
#[repr(C)]
pub struct ContextScope<'b, 's, P = HandleScope<'s>>(ScopeData, PhantomData<(&'b (), &'s (), P)>);

impl<'s, 'i> PinnedRef<'s, HandleScope<'i>> {
    /// A handle scope with no realm entered (`v8::scope!`).
    pub fn root(_isolate: &mut Isolate) -> Self {
        PinnedRef(ScopeData::handles(ROOT), PhantomData)
    }

    /// A handle scope inside `context` (`v8::scope_with_context!`).
    pub fn root_in<C: ToLocal<Context>>(_isolate: &mut Isolate, context: C) -> Self {
        let mut data = ScopeData::handles(ROOT | REALM);
        // SAFETY: the context is a live global object.
        data.realm = unsafe { smc_enter(context.to_handle()) };
        PinnedRef(data, PhantomData)
    }

    /// The scope of a native call, whose handles the caller releases.
    pub fn callback() -> Self {
        PinnedRef(ScopeData { top: NO_TOP, flags: 0, realm: std::ptr::null_mut() }, PhantomData)
    }

    pub fn get_current_context(&mut self) -> Local<'s, Context> {
        // SAFETY: a realm is entered whenever JavaScript values are in use.
        Local::from_handle(unsafe { smc_current_global() })
    }

    pub fn throw_exception(&mut self, exception: Local<'s, Value>) -> Local<'s, Value> {
        // SAFETY: the handle is live.
        unsafe { smc_throw(exception.0) };
        undefined(self).into()
    }

    pub fn perform_microtask_checkpoint(&mut self) {
        // SAFETY: runs queued jobs.
        unsafe { smc_run_jobs() }
    }

    /// The context of the script that is running, which inside an op is its
    /// caller's rather than the op function's own.
    pub fn get_entered_or_microtask_context(&mut self) -> Local<'s, Context> {
        // SAFETY: a realm is entered whenever JavaScript values are in use.
        Local::from_handle(unsafe { smc_caller_global() })
    }

    // Nothing terminates execution here: see `Isolate`.
    pub fn is_execution_terminating(&self) -> bool {
        false
    }
    pub fn cancel_terminate_execution(&self) -> bool {
        false
    }
}

impl<'a, 's, 'i> PinnedRef<'a, TryCatch<'s, 's, HandleScope<'i>>> {
    pub fn new_try_catch(_parent: &'a mut PinScope<'s, 'i>) -> Self {
        PinnedRef(ScopeData { top: NO_TOP, flags: TRY, realm: std::ptr::null_mut() }, PhantomData)
    }
}

impl<'a, 's, 'p, 'i> PinnedRef<'a, TryCatch<'s, 'p, HandleScope<'i>>> {

    pub fn has_caught(&self) -> bool {
        // SAFETY: reads the pending-exception flag.
        unsafe { smc_exception_pending() }
    }

    /// The caught exception. It stays caught: reading it again returns it again.
    pub fn exception(&mut self) -> Option<Local<'s, Value>> {
        // SAFETY: takes the pending exception and re-throws it, to leave it pending.
        unsafe {
            if !smc_exception_pending() {
                return None;
            }
            let exception = smc_exception_take();
            smc_throw(exception);
            Some(Local::from_handle(exception))
        }
    }

    pub fn message(&mut self) -> Option<Local<'s, Message>> {
        self.exception().map(|e| Local::from_handle(e.0))
    }

    pub fn stack_trace(&mut self) -> Option<Local<'s, Value>> {
        let exception = self.exception()?;
        let object = Local::<Object>::try_from(exception).ok()?;
        let key = String::new(self, "stack")?;
        let saved = self.take_pending();
        let stack = object.get(self, key.into());
        self.restore_pending(saved);
        stack
    }

    pub fn reset(&mut self) {
        // SAFETY: clears the pending exception.
        unsafe { smc_exception_clear() }
    }

    pub fn rethrow(&mut self) -> Option<Local<'s, Value>> {
        self.0.flags |= RETHROWN;
        self.exception()
    }

    pub fn has_terminated(&self) -> bool {
        false
    }

    pub fn can_continue(&self) -> bool {
        true
    }

    fn take_pending(&mut self) -> H {
        // SAFETY: takes the pending exception, if any.
        unsafe { if smc_exception_pending() { smc_exception_take() } else { 0 } }
    }

    fn restore_pending(&mut self, saved: H) {
        if saved != 0 {
            // SAFETY: the handle is live.
            unsafe { smc_throw(saved) }
        }
    }
}

impl<'a, 's, 'p, 'i> Deref for PinnedRef<'a, TryCatch<'s, 'p, HandleScope<'i>>> {
    type Target = PinScope<'s, 'i>;
    fn deref(&self) -> &Self::Target {
        // SAFETY: every scope is a `ScopeData`.
        unsafe { &*(self as *const Self as *const Self::Target) }
    }
}
impl<'a, 's, 'p, 'i> DerefMut for PinnedRef<'a, TryCatch<'s, 'p, HandleScope<'i>>> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: every scope is a `ScopeData`.
        unsafe { &mut *(self as *mut Self as *mut Self::Target) }
    }
}

impl<'b, 's, 'i> ContextScope<'b, 's, HandleScope<'i>> {
    pub fn new(_parent: &'b mut PinScope<'s, 'i>, context: Local<'s, Context>) -> Self {
        // SAFETY: the context is a live global object.
        let realm = unsafe { smc_enter(context.0) };
        ContextScope(ScopeData { top: NO_TOP, flags: REALM, realm }, PhantomData)
    }
}
impl<'b, 's, 'i> Deref for ContextScope<'b, 's, HandleScope<'i>> {
    type Target = PinScope<'s, 'i>;
    fn deref(&self) -> &Self::Target {
        // SAFETY: every scope is a `ScopeData`.
        unsafe { &*(self as *const Self as *const Self::Target) }
    }
}
impl<'b, 's, 'i> DerefMut for ContextScope<'b, 's, HandleScope<'i>> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: every scope is a `ScopeData`.
        unsafe { &mut *(self as *mut Self as *mut Self::Target) }
    }
}

#[macro_export]
macro_rules! __v8_scope {
    (let $scope:ident, $isolate:expr) => {
        let $scope = &mut $crate::v8::PinnedRef::<$crate::v8::HandleScope>::root($isolate);
    };
}
#[macro_export]
macro_rules! __v8_scope_with_context {
    ($scope:ident, $isolate:expr, $context:expr) => {
        let $scope = &mut $crate::v8::PinnedRef::<$crate::v8::HandleScope>::root_in($isolate, $context);
    };
}
#[macro_export]
macro_rules! __v8_tc_scope {
    (let $tc:ident, $scope:expr) => {
        let $tc = &mut $crate::v8::PinnedRef::new_try_catch($scope);
    };
}
pub use crate::{__v8_scope as scope, __v8_scope_with_context as scope_with_context, __v8_tc_scope as tc_scope};

// --- handles ---

#[repr(transparent)]
pub struct Local<'s, T>(pub(crate) H, PhantomData<(&'s (), *const T)>);

impl<T> Clone for Local<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Local<'_, T> {}

impl<'s, T> Local<'s, T> {
    pub(crate) fn from_handle(h: H) -> Self {
        Local(h, PhantomData)
    }

    pub(crate) fn optional(h: H) -> Option<Self> {
        (h != 0).then_some(Local(h, PhantomData))
    }

    pub fn new<S, X: ToLocal<T>>(_scope: &mut S, handle: X) -> Self {
        Local::from_handle(handle.to_handle())
    }

    /// Reinterprets the handle, unchecked, as rusty_v8's `cast` does in release builds.
    pub fn cast<U>(self) -> Local<'s, U> {
        Local::from_handle(self.0)
    }

    pub(crate) fn handle(self) -> H {
        self.0
    }
}

impl<T> Deref for Local<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: every value type is a transparent wrapper of a handle.
        unsafe { &*(self as *const Self as *const T) }
    }
}

impl<T, U> PartialEq<Local<'_, U>> for Local<'_, T> {
    fn eq(&self, other: &Local<'_, U>) -> bool {
        // SAFETY: both handles are live.
        unsafe { smc_same(self.0, other.0) }
    }
}

/// Something `Local::new` and `Global::new` accept: a local or a global, by
/// value or by reference.
pub trait ToLocal<T> {
    /// A stack handle for the value.
    fn to_handle(&self) -> H;
}
impl<T> ToLocal<T> for Local<'_, T> {
    fn to_handle(&self) -> H {
        self.0
    }
}
impl<T> ToLocal<T> for Global<T> {
    fn to_handle(&self) -> H {
        // SAFETY: the slot is live while the Global is.
        unsafe { smc_global_get(self.0) }
    }
}
impl<T, X: ToLocal<T>> ToLocal<T> for &X {
    fn to_handle(&self) -> H {
        (*self).to_handle()
    }
}

#[repr(transparent)]
pub struct Global<T>(u32, PhantomData<T>);

// SAFETY: rusty_v8's Global is Send and Sync and obscura stores it in such
// types; this build is single-threaded.
unsafe impl<T> Send for Global<T> {}
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub fn new<S, X: ToLocal<T>>(_scope: &mut S, handle: X) -> Self {
        // SAFETY: the stack is restored after the slot holds the value.
        unsafe {
            let top = smc_top();
            let global = smc_global_new(handle.to_handle());
            smc_truncate(top);
            Global(global, PhantomData)
        }
    }

    pub(crate) fn from_handle(h: H) -> Self {
        // SAFETY: the handle is live.
        Global(unsafe { smc_global_new(h) }, PhantomData)
    }

    /// Runs `f` with a temporary stack handle for the value.
    pub(crate) fn with<R>(&self, f: impl FnOnce(H) -> R) -> R {
        // SAFETY: the temporary handle is released after `f`.
        unsafe {
            let top = smc_top();
            let result = f(smc_global_get(self.0));
            smc_truncate(top);
            result
        }
    }

    pub fn open<'s, S>(&self, _scope: &mut S) -> Local<'s, T> {
        Local::from_handle(self.to_handle())
    }
}

impl<T> Clone for Global<T> {
    fn clone(&self) -> Self {
        self.with(Global::from_handle)
    }
}
impl<T> Drop for Global<T> {
    fn drop(&mut self) {
        // SAFETY: the slot is this Global's.
        unsafe { smc_global_drop(self.0) }
    }
}
impl<T, U> PartialEq<Global<U>> for Global<T> {
    fn eq(&self, other: &Global<U>) -> bool {
        // SAFETY: both slots are live.
        unsafe { smc_global_same(self.0, other.0) }
    }
}
impl<T> Eq for Global<T> {}
impl<T, U> PartialEq<Local<'_, U>> for Global<T> {
    fn eq(&self, other: &Local<'_, U>) -> bool {
        // SAFETY: the slot and the handle are live.
        unsafe { smc_global_is(self.0, other.0) }
    }
}
impl<T, U> PartialEq<Global<U>> for Local<'_, T> {
    fn eq(&self, other: &Global<U>) -> bool {
        other == self
    }
}

/// A weak reference. SpiderMonkey has no cheap equivalent here, so it holds
/// the value strongly; obscura only uses it in its WebGL backend.
pub struct Weak<T>(Global<T>);
impl<T> Weak<T> {
    pub fn new<S, X: ToLocal<T>>(scope: &mut S, handle: X) -> Self {
        Weak(Global::new(scope, handle))
    }
    pub fn to_local<'s, S>(&self, scope: &mut S) -> Option<Local<'s, T>> {
        Some(self.0.open(scope))
    }
    pub fn to_global<S>(&self, _scope: &mut S) -> Option<Global<T>> {
        Some(self.0.clone())
    }
    pub fn is_empty(&self) -> bool {
        false
    }
}

// --- value types ---

macro_rules! value_types {
    ($($name:ident : $parent:ident [$($ancestor:ident),*] $check:expr;)*) => {$(
        #[repr(transparent)]
        pub struct $name(H);
        impl Deref for $name {
            type Target = $parent;
            fn deref(&self) -> &$parent {
                // SAFETY: both are transparent wrappers of a handle.
                unsafe { &*(self as *const Self as *const $parent) }
            }
        }
        $(impl<'s> From<Local<'s, $name>> for Local<'s, $ancestor> {
            fn from(l: Local<'s, $name>) -> Self {
                Local::from_handle(l.0)
            }
        })*
        impl<'s> TryFrom<Local<'s, Value>> for Local<'s, $name> {
            type Error = DataError;
            fn try_from(l: Local<'s, Value>) -> Result<Self, DataError> {
                let check: fn(H) -> bool = $check;
                if check(l.0) { Ok(Local::from_handle(l.0)) } else { Err(DataError(stringify!($name))) }
            }
        }
    )*};
}

#[derive(Debug)]
pub struct DataError(&'static str);
impl std::fmt::Display for DataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "value is not a {}", self.0)
    }
}
impl std::error::Error for DataError {}

fn kind(h: H) -> u32 {
    // SAFETY: the handle is live.
    unsafe { smc_kind(h) }
}

/// The shim's builtin classes: 8 is an ArrayBuffer, 9 a view of one.
fn class(h: H) -> u32 {
    // SAFETY: the handle is live.
    unsafe { smc_class(h) }
}

#[repr(transparent)]
pub struct Value(H);
/// What a handle refers to before it is known to be a value.
pub type Data = Value;

value_types! {
    Primitive: Value [Value] |h| kind(h) < 6;
    Boolean: Primitive [Primitive, Value] |h| kind(h) == 2;
    Number: Primitive [Primitive, Value] |h| kind(h) == 3;
    Integer: Number [Number, Primitive, Value] |h| kind(h) == 3;
    Name: Primitive [Primitive, Value] |h| matches!(kind(h), 4 | 5);
    String: Name [Name, Primitive, Value] |h| kind(h) == 4;
    Symbol: Name [Name, Primitive, Value] |h| kind(h) == 5;
    Object: Value [Value] |h| kind(h) >= 6 && kind(h) != 8;
    Function: Object [Object, Value] |h| kind(h) == 7;
    Array: Object [Object, Value] |h| unsafe { smc_is_array(h) };
    Promise: Object [Object, Value] |h| unsafe { smc_is_promise(h) };
    ArrayBuffer: Object [Object, Value] |h| class(h) == 8;
    SharedArrayBuffer: Object [Object, Value] |h| class(h) == 8;
    ArrayBufferView: Object [Object, Value] |h| class(h) == 9;
    Uint8Array: ArrayBufferView [ArrayBufferView, Object, Value] |h| class(h) == 9;
    Context: Value [Value] |h| kind(h) == 6;
    Script: Value [Value] |h| kind(h) == 3;
    Message: Value [Value] |_| true;
    Private: Value [Value] |h| kind(h) == 6;
}

impl Value {
    pub fn is_undefined(&self) -> bool {
        kind(self.0) == 0
    }
    pub fn is_null(&self) -> bool {
        kind(self.0) == 1
    }
    pub fn is_null_or_undefined(&self) -> bool {
        kind(self.0) < 2
    }
    pub fn is_boolean(&self) -> bool {
        kind(self.0) == 2
    }
    pub fn is_true(&self) -> bool {
        self.is_boolean() && self.boolean_value(&mut ())
    }
    pub fn is_false(&self) -> bool {
        self.is_boolean() && !self.boolean_value(&mut ())
    }
    pub fn is_number(&self) -> bool {
        kind(self.0) == 3
    }
    pub fn is_string(&self) -> bool {
        kind(self.0) == 4
    }
    pub fn is_symbol(&self) -> bool {
        kind(self.0) == 5
    }
    pub fn is_object(&self) -> bool {
        matches!(kind(self.0), 6 | 7)
    }
    pub fn is_function(&self) -> bool {
        kind(self.0) == 7
    }
    pub fn is_array(&self) -> bool {
        // SAFETY: the handle is live.
        unsafe { smc_is_array(self.0) }
    }
    pub fn is_promise(&self) -> bool {
        // SAFETY: the handle is live.
        unsafe { smc_is_promise(self.0) }
    }
    pub fn is_big_int(&self) -> bool {
        kind(self.0) == 8
    }
    pub fn is_array_buffer(&self) -> bool {
        class(self.0) == 8
    }
    pub fn is_array_buffer_view(&self) -> bool {
        class(self.0) == 9
    }
    pub fn boolean_value<S>(&self, _scope: &mut S) -> bool {
        // SAFETY: the handle is live.
        unsafe { smc_to_bool(self.0) }
    }
    pub fn number_value<S>(&self, _scope: &mut S) -> Option<f64> {
        let mut out = 0.0;
        // SAFETY: the handle is live.
        unsafe { smc_to_number(self.0, &mut out) }.then_some(out)
    }
    pub fn integer_value<S>(&self, scope: &mut S) -> Option<i64> {
        self.number_value(scope).map(|n| n as i64)
    }
    pub fn int32_value<S>(&self, scope: &mut S) -> Option<i32> {
        self.number_value(scope).map(|n| n as i64 as i32)
    }
    pub fn uint32_value<S>(&self, scope: &mut S) -> Option<u32> {
        self.number_value(scope).map(|n| n as i64 as u32)
    }
    pub fn to_string<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Option<Local<'s, String>> {
        let text = ffi::to_string(self.0)?;
        Local::optional(ffi::string(&text))
    }
    pub fn to_rust_string_lossy<S>(&self, _scope: &mut S) -> std::string::String {
        ffi::to_string(self.0).unwrap_or_default()
    }
    pub fn to_object<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Object>> {
        self.is_object().then(|| Local::from_handle(self.0))
    }
    pub fn strict_equals(&self, other: Local<'_, Value>) -> bool {
        // SAFETY: both handles are live.
        unsafe { smc_strict_equals(self.0, other.0) }
    }
    pub fn same_value(&self, other: Local<'_, Value>) -> bool {
        self.strict_equals(other)
    }
}

pub fn undefined<'s>(_scope: &mut PinScope<'s, '_>) -> Local<'s, Primitive> {
    // SAFETY: pushes a value.
    Local::from_handle(unsafe { smc_undefined() })
}
pub fn null<'s>(_scope: &mut PinScope<'s, '_>) -> Local<'s, Primitive> {
    // SAFETY: pushes a value.
    Local::from_handle(unsafe { smc_null() })
}

impl Boolean {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>, value: bool) -> Local<'s, Boolean> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_bool(value) })
    }
}
impl Number {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>, value: f64) -> Local<'s, Number> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_number(value) })
    }
    pub fn value(&self) -> f64 {
        let mut out = 0.0;
        // SAFETY: the handle is a number.
        unsafe { smc_to_number(self.0, &mut out) };
        out
    }
}
impl Integer {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>, value: i32) -> Local<'s, Integer> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_number(value as f64) })
    }
    pub fn new_from_unsigned<'s>(_scope: &mut PinScope<'s, '_>, value: u32) -> Local<'s, Integer> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_number(value as f64) })
    }
    pub fn value(&self) -> i64 {
        let mut out = 0.0;
        // SAFETY: the handle is a number.
        unsafe { smc_to_number(self.0, &mut out) };
        out as i64
    }
}

impl String {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>, value: &str) -> Option<Local<'s, String>> {
        Local::optional(ffi::string(value))
    }
    pub fn empty<'s>(_scope: &mut PinScope<'s, '_>) -> Local<'s, String> {
        Local::from_handle(ffi::string(""))
    }
    pub fn length(&self) -> usize {
        ffi::to_string(self.0).map_or(0, |s| s.encode_utf16().count())
    }
    pub fn to_rust_string_lossy<S>(&self, _scope: &mut S) -> std::string::String {
        ffi::to_string(self.0).unwrap_or_default()
    }
}

impl Private {
    /// The private key shared by everything that asks for `name`. It is a
    /// WeakMap the engine keeps: see `smc_private`.
    pub fn for_api<'s>(_scope: &mut PinScope<'s, '_>, name: Option<Local<'s, String>>) -> Local<'s, Private> {
        let name = name.and_then(|n| ffi::to_string(n.0)).unwrap_or_default();
        // SAFETY: the shim copies the name.
        Local::from_handle(unsafe { smc_private(name.as_ptr() as *const c_char, name.len()) })
    }
}

#[derive(Default)]
pub struct GetPropertyNamesArgs;

impl Object {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>) -> Local<'s, Object> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_object() })
    }
    pub fn get<'s>(&self, _scope: &mut PinScope<'s, '_>, key: Local<'_, Value>) -> Option<Local<'s, Value>> {
        // SAFETY: both handles are live.
        Local::optional(unsafe { smc_get(self.0, key.0) })
    }
    pub fn set(&self, _scope: &mut PinScope<'_, '_>, key: Local<'_, Value>, value: Local<'_, Value>) -> Option<bool> {
        // SAFETY: the handles are live.
        unsafe { smc_set(self.0, key.0, value.0) }.then_some(true)
    }
    pub fn create_data_property(&self, _scope: &mut PinScope<'_, '_>, key: Local<'_, Name>, value: Local<'_, Value>) -> Option<bool> {
        // SAFETY: the handles are live.
        unsafe { smc_define(self.0, key.0, value.0) }.then_some(true)
    }
    pub fn get_index<'s>(&self, _scope: &mut PinScope<'s, '_>, index: u32) -> Option<Local<'s, Value>> {
        // SAFETY: the handle is live.
        Local::optional(unsafe { smc_get_index(self.0, index) })
    }
    pub fn set_index(&self, _scope: &mut PinScope<'_, '_>, index: u32, value: Local<'_, Value>) -> Option<bool> {
        // SAFETY: the handles are live.
        unsafe { smc_set_index(self.0, index, value.0) }.then_some(true)
    }
    pub fn has(&self, _scope: &mut PinScope<'_, '_>, key: Local<'_, Value>) -> Option<bool> {
        // SAFETY: both handles are live.
        match unsafe { smc_has(self.0, key.0) } {
            2 => None,
            found => Some(found == 1),
        }
    }
    pub fn delete(&self, _scope: &mut PinScope<'_, '_>, key: Local<'_, Value>) -> Option<bool> {
        // SAFETY: both handles are live.
        unsafe { smc_delete(self.0, key.0) }.then_some(true)
    }
    pub fn get_private<'s>(&self, _scope: &mut PinScope<'s, '_>, key: Local<'_, Private>) -> Option<Local<'s, Value>> {
        // SAFETY: the handles are live.
        Local::optional(unsafe { smc_private_get(key.0, self.0) })
    }
    pub fn set_private(&self, _scope: &mut PinScope<'_, '_>, key: Local<'_, Private>, value: Local<'_, Value>) -> Option<bool> {
        // SAFETY: the handles are live.
        unsafe { smc_private_set(key.0, self.0, value.0) }.then_some(true)
    }
    pub fn has_private(&self, scope: &mut PinScope<'_, '_>, key: Local<'_, Private>) -> Option<bool> {
        self.get_private(scope, key).map(|value| !value.is_undefined())
    }
    pub fn get_own_property_names<'s>(&self, _scope: &mut PinScope<'s, '_>, _args: GetPropertyNamesArgs) -> Option<Local<'s, Array>> {
        // SAFETY: the handle is live.
        Local::optional(unsafe { smc_own_keys(self.0) })
    }
    /// The context (global object) the object was created in.
    pub fn get_creation_context<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Context>> {
        // SAFETY: the handle is live.
        Local::optional(unsafe { smc_global_of(self.0) })
    }
}

impl Array {
    pub fn new<'s>(_scope: &mut PinScope<'s, '_>, length: i32) -> Local<'s, Array> {
        // SAFETY: pushes a value.
        Local::from_handle(unsafe { smc_array(length.max(0) as u32) })
    }
    pub fn new_with_elements<'s>(scope: &mut PinScope<'s, '_>, elements: &[Local<'_, Value>]) -> Local<'s, Array> {
        let array = Array::new(scope, elements.len() as i32);
        for (index, element) in elements.iter().enumerate() {
            array.set_index(scope, index as u32, *element);
        }
        array
    }
    pub fn length(&self) -> u32 {
        let mut len = 0;
        // SAFETY: the handle is an array.
        unsafe { smc_array_length(self.0, &mut len) };
        len
    }
}

impl Function {
    pub fn call<'s>(&self, _scope: &mut PinScope<'s, '_>, receiver: Local<'_, Value>, args: &[Local<'_, Value>]) -> Option<Local<'s, Value>> {
        let argv: Vec<H> = args.iter().map(|a| a.0).collect();
        // SAFETY: the handles are live and `argv` outlives the call.
        Local::optional(unsafe { smc_call(self.0, receiver.0, argv.as_ptr(), argv.len() as u32) })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

impl Promise {
    pub fn state(&self) -> PromiseState {
        // SAFETY: the handle is a promise.
        match unsafe { smc_promise_state(self.0) } {
            1 => PromiseState::Fulfilled,
            2 => PromiseState::Rejected,
            _ => PromiseState::Pending,
        }
    }
    pub fn result<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Local<'s, Value> {
        // SAFETY: the handle is a promise.
        Local::from_handle(unsafe { smc_promise_result(self.0) })
    }
}

#[derive(Default)]
pub struct ContextOptions;

impl Context {
    pub fn global<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Local<'s, Object> {
        Local::from_handle(self.0)
    }
    /// A new context with the runtime's bootstrap already run in it, which is
    /// what restoring obscura's snapshot gives on V8.
    pub fn from_snapshot<'s>(_scope: &mut PinScope<'s, '_>, _index: usize, _options: ContextOptions) -> Option<Local<'s, Context>> {
        Local::optional(crate::runtime::new_bootstrapped_context()?)
    }
    // deno_core keeps per-context state in embedder slots; this runtime keeps
    // it per runtime, so there is nothing to carry between contexts.
    ///
    /// # Safety
    /// None to uphold here: it reads nothing. Unsafe as in rusty_v8.
    pub unsafe fn get_aligned_pointer_from_embedder_data(&self, _slot: i32) -> *mut c_void {
        std::ptr::null_mut()
    }
    /// # Safety
    /// None to uphold here: it stores nothing. Unsafe as in rusty_v8.
    pub unsafe fn set_aligned_pointer_in_embedder_data(&self, _slot: i32, _pointer: *mut c_void) {}
    pub fn clear_all_slots(&self) {}
    /// Data the embedder keeps on the context.
    pub fn set_embedder_data(&self, slot: i32, value: Local<'_, Value>) {
        // SAFETY: the handles are live.
        unsafe { smc_slot_set(self.0, slot as u32, value.0) }
    }
    pub fn get_embedder_data<'s>(&self, _scope: &mut PinScope<'s, '_>, slot: i32) -> Option<Local<'s, Value>> {
        // SAFETY: the handle is a global object.
        Local::optional(unsafe { smc_slot_get(self.0, slot as u32) })
    }
    // Every realm is in one compartment, so they can always reach each other.
    pub fn use_default_security_token(&self) {}
    pub fn get_security_token<'s>(&self, scope: &mut PinScope<'s, '_>) -> Local<'s, Value> {
        undefined(scope).into()
    }
    pub fn set_security_token(&self, _token: Local<'_, Value>) {}
}

pub struct ScriptOrigin<'s> {
    name: Local<'s, Value>,
    line: i32,
}

impl<'s> ScriptOrigin<'s> {
    #[expect(clippy::too_many_arguments, reason = "rusty_v8's signature, which obscura calls")]
    pub fn new(
        _scope: &mut PinScope<'s, '_>,
        resource_name: Local<'s, Value>,
        resource_line_offset: i32,
        _resource_column_offset: i32,
        _resource_is_shared_cross_origin: bool,
        _script_id: i32,
        _source_map_url: Option<Local<'s, Value>>,
        _resource_is_opaque: bool,
        _is_wasm: bool,
        _is_module: bool,
        _host_defined_options: Option<Local<'s, Data>>,
    ) -> Self {
        ScriptOrigin { name: resource_name, line: resource_line_offset }
    }
}

impl Script {
    pub fn compile<'s>(_scope: &mut PinScope<'s, '_>, source: Local<'_, String>, origin: Option<&ScriptOrigin<'_>>) -> Option<Local<'s, Script>> {
        let source = ffi::to_string(source.0)?;
        let (url, line) = match origin {
            Some(origin) => (ffi::to_string(origin.name.0).unwrap_or_default(), origin.line.max(0) as u32 + 1),
            None => (std::string::String::new(), 1),
        };
        Local::optional(crate::runtime::compile(&source, &url, line))
    }
    pub fn run<'s>(&self, _scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Value>> {
        // SAFETY: the handle is a compiled script's slot number.
        Local::optional(unsafe { smc_run(self.0) })
    }
}

pub struct UnboundScript;
impl UnboundScript {
    /// There is no code cache: a script is compiled each time it is loaded.
    pub fn create_code_cache(&self) -> Option<Vec<u8>> {
        None
    }
}
impl Script {
    pub fn get_unbound_script<S>(&self, _scope: &mut S) -> UnboundScript {
        UnboundScript
    }
}

pub mod script_compiler {
    use super::*;

    pub struct CachedData;
    impl CachedData {
        pub fn new(_data: &[u8]) -> Self {
            CachedData
        }
        /// Always rejected, as there is nothing to consume.
        pub fn rejected(&self) -> bool {
            true
        }
    }
    pub struct Source<'s> {
        source: Local<'s, String>,
        url: std::string::String,
        line: u32,
    }
    impl<'s> Source<'s> {
        pub fn new(source: Local<'s, String>, origin: Option<&ScriptOrigin<'_>>) -> Self {
            let (url, line) = match origin {
                Some(origin) => (ffi::to_string(origin.name.0).unwrap_or_default(), origin.line.max(0) as u32 + 1),
                None => (std::string::String::new(), 1),
            };
            Source { source, url, line }
        }
        pub fn new_with_cached_data(source: Local<'s, String>, origin: Option<&ScriptOrigin<'_>>, _cached: CachedData) -> Self {
            Self::new(source, origin)
        }
        pub fn get_cached_data(&self) -> Option<&CachedData> {
            None
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum CompileOptions {
        NoCompileOptions,
        ConsumeCodeCache,
        EagerCompile,
    }
    #[derive(Clone, Copy)]
    pub enum NoCacheReason {
        NoReason,
    }
    pub fn compile<'s>(_scope: &mut PinScope<'s, '_>, source: &mut Source<'_>, _options: CompileOptions, _reason: NoCacheReason) -> Option<Local<'s, Script>> {
        let text = ffi::to_string(source.source.0)?;
        Local::optional(crate::runtime::compile(&text, &source.url, source.line))
    }
}

pub mod json {
    use super::*;

    pub fn parse<'s>(_scope: &mut PinScope<'s, '_>, text: Local<'_, String>) -> Option<Local<'s, Value>> {
        let text = ffi::to_string(text.0)?;
        // SAFETY: the shim copies the text.
        Local::optional(unsafe { smc_json_parse(text.as_ptr() as *const c_char, text.len()) })
    }
    pub fn stringify<'s>(scope: &mut PinScope<'s, '_>, value: Local<'_, Value>) -> Option<Local<'s, String>> {
        let json: serde_json::Value = crate::serde_v8::from_handle(value.0).ok()?;
        String::new(scope, &json.to_string())
    }
}

pub struct Exception;
impl Exception {
    fn make<'s>(kind: u32, message: Local<'_, String>) -> Local<'s, Value> {
        // SAFETY: the handle is a string.
        Local::from_handle(unsafe { smc_new_error(kind, message.0) })
    }
    pub fn error<'s>(_scope: &mut PinScope<'s, '_>, message: Local<'_, String>) -> Local<'s, Value> {
        Self::make(0, message)
    }
    pub fn type_error<'s>(_scope: &mut PinScope<'s, '_>, message: Local<'_, String>) -> Local<'s, Value> {
        Self::make(1, message)
    }
    pub fn range_error<'s>(_scope: &mut PinScope<'s, '_>, message: Local<'_, String>) -> Local<'s, Value> {
        Self::make(2, message)
    }
}

// --- shared memory ---
//
// The engine is built without shared memory, so there is no SharedArrayBuffer.
// obscura offers one to pages for a wait/notify fast path and falls back when
// it gets null.

pub struct BackingStore;
pub struct SharedRef<T>(PhantomData<T>);
impl<T> Clone for SharedRef<T> {
    fn clone(&self) -> Self {
        SharedRef(PhantomData)
    }
}
pub struct UniqueRef<T>(PhantomData<T>);
impl<T> UniqueRef<T> {
    pub fn make_shared(self) -> SharedRef<T> {
        SharedRef(PhantomData)
    }
}
impl SharedRef<BackingStore> {
    pub fn data(&self) -> Option<std::ptr::NonNull<c_void>> {
        None
    }
    pub fn byte_length(&self) -> usize {
        0
    }
}
impl SharedArrayBuffer {
    pub fn new_backing_store<S>(_scope: &mut S, _byte_length: usize) -> UniqueRef<BackingStore> {
        UniqueRef(PhantomData)
    }
    pub fn with_backing_store<'s>(scope: &mut PinScope<'s, '_>, _store: &SharedRef<BackingStore>) -> Local<'s, Value> {
        null(scope).into()
    }
}

// --- the isolate ---

/// The engine instance. There is one per process, so this carries no state.
pub struct Isolate(());
pub struct OwnedIsolate(Isolate);

impl OwnedIsolate {
    pub(crate) fn new() -> Self {
        OwnedIsolate(Isolate(()))
    }
}
impl Deref for OwnedIsolate {
    type Target = Isolate;
    fn deref(&self) -> &Isolate {
        &self.0
    }
}
impl DerefMut for OwnedIsolate {
    fn deref_mut(&mut self) -> &mut Isolate {
        &mut self.0
    }
}

impl Isolate {
    /// V8 isolates are entered per thread; there is one thread here.
    ///
    /// # Safety
    /// None to uphold here: it does nothing. Unsafe as in rusty_v8.
    pub unsafe fn enter(&mut self) {}
    /// # Safety
    /// None to uphold here: it does nothing. Unsafe as in rusty_v8.
    pub unsafe fn exit(&mut self) {}
    pub fn thread_safe_handle(&self) -> IsolateHandle {
        IsolateHandle(())
    }
    // Nothing can interrupt a running script from inside a single-threaded
    // guest; the host bounds execution (fuel, epochs) instead.
    pub fn terminate_execution(&self) -> bool {
        false
    }
    pub fn cancel_terminate_execution(&self) -> bool {
        false
    }
    pub fn is_execution_terminating(&self) -> bool {
        false
    }
    pub fn low_memory_notification(&mut self) {
        // SAFETY: runs a collection.
        unsafe { smc_gc() }
    }
    pub fn get_heap_statistics(&mut self) -> HeapStatistics {
        // SAFETY: reads a counter.
        HeapStatistics { used: unsafe { smc_heap_bytes() } }
    }
    pub fn perform_microtask_checkpoint(&mut self) {
        // SAFETY: runs queued jobs.
        unsafe { smc_run_jobs() }
    }
}

#[derive(Clone)]
pub struct IsolateHandle(());
impl IsolateHandle {
    pub fn terminate_execution(&self) -> bool {
        false
    }
    pub fn cancel_terminate_execution(&self) -> bool {
        false
    }
    pub fn is_execution_terminating(&self) -> bool {
        false
    }
    pub fn request_interrupt(&self, _callback: InterruptCallback, _data: *mut c_void) -> bool {
        false
    }
}
pub type InterruptCallback = unsafe extern "C" fn(isolate: &mut Isolate, data: *mut c_void);

pub struct HeapStatistics {
    used: usize,
}
impl HeapStatistics {
    pub fn used_heap_size(&self) -> usize {
        self.used
    }
    pub fn total_heap_size(&self) -> usize {
        self.used
    }
    pub fn heap_size_limit(&self) -> usize {
        crate::runtime::HEAP_LIMIT_MB as usize * 1024 * 1024
    }
    pub fn external_memory(&self) -> usize {
        0
    }
    pub fn malloced_memory(&self) -> usize {
        0
    }
}

pub struct V8;
impl V8 {
    /// V8's flags mean nothing to SpiderMonkey; they are accepted and ignored.
    pub fn set_flags_from_string(_flags: &str) {}
}

pub mod icu {
    /// The engine is built without Intl, so there is no locale to set.
    pub fn set_default_locale(_locale: &str) {}
}

pub(crate) fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}
