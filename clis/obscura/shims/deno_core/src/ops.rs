//! Ops: the Rust functions JavaScript calls, their state, and what `#[op2]`
//! expands to.

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use deno_error::{JsErrorBox, JsErrorClass};

use crate::ffi::{self, *};
use crate::runtime::Shared;
use crate::v8;

// --- state ---

/// Values by type, shared by every op of a runtime.
#[derive(Default)]
pub struct OpState {
    data: HashMap<TypeId, Box<dyn Any>>,
    pub resource_table: ResourceTable,
}

impl OpState {
    pub fn put<T: 'static>(&mut self, value: T) {
        self.data.insert(TypeId::of::<T>(), Box::new(value));
    }
    pub fn has<T: 'static>(&self) -> bool {
        self.data.contains_key(&TypeId::of::<T>())
    }
    pub fn try_borrow<T: 'static>(&self) -> Option<&T> {
        self.data.get(&TypeId::of::<T>()).and_then(|value| value.downcast_ref())
    }
    #[expect(clippy::should_implement_trait, reason = "deno_core's OpState API, which obscura calls by this name")]
    pub fn borrow<T: 'static>(&self) -> &T {
        self.try_borrow().unwrap_or_else(|| panic!("no {} in OpState", std::any::type_name::<T>()))
    }
    pub fn try_borrow_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.data.get_mut(&TypeId::of::<T>()).and_then(|value| value.downcast_mut())
    }
    #[expect(clippy::should_implement_trait, reason = "deno_core's OpState API, which obscura calls by this name")]
    pub fn borrow_mut<T: 'static>(&mut self) -> &mut T {
        self.try_borrow_mut().unwrap_or_else(|| panic!("no {} in OpState", std::any::type_name::<T>()))
    }
    pub fn try_take<T: 'static>(&mut self) -> Option<T> {
        self.data.remove(&TypeId::of::<T>()).and_then(|value| value.downcast().ok()).map(|value| *value)
    }
    pub fn take<T: 'static>(&mut self) -> T {
        self.try_take().unwrap_or_else(|| panic!("no {} in OpState", std::any::type_name::<T>()))
    }
}

// --- resources ---

pub type ResourceId = u32;

pub trait Resource: Any {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed("resource")
    }
    fn close(self: Rc<Self>) {}
}

#[derive(Debug)]
pub struct ResourceError(&'static str);
impl std::fmt::Display for ResourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ResourceError {}

#[derive(Default)]
pub struct ResourceTable {
    resources: BTreeMap<ResourceId, Rc<dyn Resource>>,
    next: ResourceId,
}

impl ResourceTable {
    pub fn add<T: Resource>(&mut self, resource: T) -> ResourceId {
        self.add_rc(Rc::new(resource))
    }
    pub fn add_rc<T: Resource>(&mut self, resource: Rc<T>) -> ResourceId {
        let rid = self.next;
        self.next += 1;
        self.resources.insert(rid, resource);
        rid
    }
    pub fn has(&self, rid: ResourceId) -> bool {
        self.resources.contains_key(&rid)
    }
    pub fn get<T: Resource>(&self, rid: ResourceId) -> Result<Rc<T>, ResourceError> {
        let resource: Rc<dyn Any> = self.get_any(rid)?;
        resource.downcast().map_err(|_| ResourceError("Bad resource ID"))
    }
    pub fn get_any(&self, rid: ResourceId) -> Result<Rc<dyn Resource>, ResourceError> {
        self.resources.get(&rid).cloned().ok_or(ResourceError("Bad resource ID"))
    }
    pub fn take<T: Resource>(&mut self, rid: ResourceId) -> Result<Rc<T>, ResourceError> {
        let resource = self.get::<T>(rid)?;
        self.resources.remove(&rid);
        Ok(resource)
    }
    pub fn take_any(&mut self, rid: ResourceId) -> Result<Rc<dyn Resource>, ResourceError> {
        self.resources.remove(&rid).ok_or(ResourceError("Bad resource ID"))
    }
    pub fn close(&mut self, rid: ResourceId) -> Result<(), ResourceError> {
        self.take_any(rid).map(|resource| resource.close())
    }
}

// --- cancellation ---

pub type AsyncResult<T> = Pin<Box<dyn Future<Output = Result<T, JsErrorBox>>>>;

#[derive(Default)]
pub struct CancelHandle {
    canceled: Cell<bool>,
    wakers: RefCell<Vec<Waker>>,
}

impl CancelHandle {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn new_rc() -> Rc<Self> {
        Rc::new(Self::new())
    }
    pub fn cancel(&self) {
        self.canceled.set(true);
        for waker in self.wakers.borrow_mut().drain(..) {
            waker.wake();
        }
    }
    pub fn is_canceled(&self) -> bool {
        self.canceled.get()
    }
}

#[derive(Debug)]
pub struct Canceled;
impl std::fmt::Display for Canceled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("operation canceled")
    }
}
impl std::error::Error for Canceled {}

pub struct Cancelable<F> {
    future: Pin<Box<F>>,
    handle: Rc<CancelHandle>,
}

impl<F: Future> Future for Cancelable<F> {
    type Output = Result<F::Output, Canceled>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.handle.is_canceled() {
            return Poll::Ready(Err(Canceled));
        }
        match self.future.as_mut().poll(cx) {
            Poll::Ready(value) => Poll::Ready(Ok(value)),
            Poll::Pending => {
                // One entry per waiting task, however often it is polled.
                let mut wakers = self.handle.wakers.borrow_mut();
                if !wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
                    wakers.push(cx.waker().clone());
                }
                Poll::Pending
            }
        }
    }
}

pub trait CancelFuture: Future + Sized {
    fn or_cancel<H: std::borrow::Borrow<Rc<CancelHandle>>>(self, handle: H) -> Cancelable<Self> {
        Cancelable { future: Box::pin(self), handle: handle.borrow().clone() }
    }
}
impl<F: Future> CancelFuture for F {}

// --- buffers ---

/// A JavaScript ArrayBuffer or view, kept alive and read in place.
pub struct JsBuffer(v8::Global<v8::Value>);

impl JsBuffer {
    fn bytes(&self) -> (*mut u8, usize) {
        self.0.with(|handle| {
            let (mut data, mut len) = (std::ptr::null_mut(), 0usize);
            // SAFETY: the handle is live; a detached buffer reads as empty.
            if unsafe { smc_buffer(handle, &mut data, &mut len) } && !data.is_null() {
                (data, len)
            } else {
                (std::ptr::NonNull::dangling().as_ptr(), 0)
            }
        })
    }
    pub fn len(&self) -> usize {
        self.bytes().1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn to_vec(&self) -> Vec<u8> {
        self.deref().to_vec()
    }
}

impl Deref for JsBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let (data, len) = self.bytes();
        // SAFETY: the buffer's storage outlives this borrow: the Global keeps
        // it alive, nothing runs JavaScript while Rust reads it, and a buffer
        // large enough to matter is not stored inline, so the collector does
        // not move it.
        unsafe { std::slice::from_raw_parts(data, len) }
    }
}
impl DerefMut for JsBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        let (data, len) = self.bytes();
        // SAFETY: as in `deref`.
        unsafe { std::slice::from_raw_parts_mut(data, len) }
    }
}
impl AsRef<[u8]> for JsBuffer {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

// --- declarations ---

/// One call from JavaScript into an op.
pub struct OpCtx {
    pub this: H,
    pub argv: H,
    pub argc: u32,
    pub state: Rc<RefCell<OpState>>,
    pub(crate) shared: Rc<Shared>,
}

/// A JavaScript exception has been thrown and is pending on the context.
#[derive(Debug)]
pub struct Thrown;
impl std::fmt::Display for Thrown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JavaScript exception was thrown")
    }
}
impl std::error::Error for Thrown {}

pub type OpResult = Result<H, Thrown>;
type Deferred = Box<dyn FnOnce() -> OpResult>;

impl OpCtx {
    /// The handle of argument `index`; undefined when it wasn't passed.
    pub fn arg(&self, index: u32) -> H {
        if index < self.argc {
            self.argv + index
        } else {
            // SAFETY: pushes a value.
            unsafe { smc_undefined() }
        }
    }

    /// Runs an async op: returns its promise, settled by the event loop once
    /// the future is done.
    pub fn spawn<T: IntoOpRet + 'static>(&self, future: impl Future<Output = T> + 'static) -> OpResult {
        self.shared.spawn_op(Box::pin(async move {
            let value = future.await;
            Box::new(move || value.into_ret()) as Deferred
        }))
    }
}

#[derive(Clone, Copy)]
pub struct OpDecl {
    pub name: &'static str,
    pub is_async: bool,
    pub call: fn(&mut OpCtx) -> OpResult,
}

#[derive(Default)]
pub struct Extension {
    pub name: &'static str,
    pub ops: Cow<'static, [OpDecl]>,
}

/// Throws `new <Class>(message)` and returns the "exception pending" result.
pub fn throw<T>(class: &str, message: &str) -> Result<T, Thrown> {
    let kind = match class {
        "TypeError" => 1,
        "RangeError" => 2,
        _ => 0,
    };
    // SAFETY: the handles are live.
    unsafe {
        let error = smc_new_error(kind, ffi::string(message));
        if error != 0 {
            smc_throw(error);
        }
    }
    Err(Thrown)
}

// --- arguments ---

pub trait FromOpArg: Sized {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown>;
}

fn number(ctx: &OpCtx, index: u32) -> Result<f64, Thrown> {
    let mut out = 0.0;
    // SAFETY: the handle is live.
    if unsafe { smc_to_number(ctx.arg(index), &mut out) } {
        Ok(out)
    } else {
        Err(Thrown)
    }
}

macro_rules! number_args {
    ($($ty:ty),*) => {$(
        impl FromOpArg for $ty {
            fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
                // Truncating, as JavaScript's own integer conversions do.
                number(ctx, index).map(|n| n as i64 as $ty)
            }
        }
    )*};
}
number_args!(u8, u16, u32, i32, u64, i64, usize, isize);

impl FromOpArg for f64 {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        number(ctx, index)
    }
}
impl FromOpArg for f32 {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        number(ctx, index).map(|n| n as f32)
    }
}
impl FromOpArg for bool {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        // SAFETY: the handle is live.
        Ok(unsafe { smc_to_bool(ctx.arg(index)) })
    }
}
impl FromOpArg for String {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        ffi::to_string(ctx.arg(index)).ok_or(Thrown)
    }
}
impl FromOpArg for Vec<u8> {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        let (mut data, mut len) = (std::ptr::null_mut(), 0usize);
        // SAFETY: the bytes are copied before anything else runs.
        unsafe {
            if !smc_buffer(ctx.arg(index), &mut data, &mut len) {
                return throw("TypeError", "expected an ArrayBuffer or a view");
            }
            Ok(if len == 0 { Vec::new() } else { std::slice::from_raw_parts(data, len).to_vec() })
        }
    }
}
impl FromOpArg for JsBuffer {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        let handle = ctx.arg(index);
        let (mut data, mut len) = (std::ptr::null_mut(), 0usize);
        // SAFETY: the handle is live.
        if !unsafe { smc_buffer(handle, &mut data, &mut len) } {
            return throw("TypeError", "expected an ArrayBuffer or a view");
        }
        Ok(JsBuffer(v8::Global::from_handle(handle)))
    }
}
impl<T: FromOpArg> FromOpArg for Option<T> {
    fn from_arg(ctx: &OpCtx, index: u32) -> Result<Self, Thrown> {
        // SAFETY: the handle is live.
        if unsafe { smc_kind(ctx.arg(index)) } < 2 {
            Ok(None)
        } else {
            T::from_arg(ctx, index).map(Some)
        }
    }
}

/// A `#[serde]` argument.
pub fn serde_arg<T: serde::de::DeserializeOwned>(ctx: &OpCtx, index: u32) -> Result<T, Thrown> {
    crate::serde_v8::from_handle(ctx.arg(index)).or_else(|error| throw("TypeError", &error.to_string()))
}

/// A `v8::Local<T>` argument.
pub fn local_arg<'s, T>(ctx: &OpCtx, index: u32) -> Result<v8::Local<'s, T>, Thrown>
where
    v8::Local<'s, T>: TryFrom<v8::Local<'s, v8::Value>>,
{
    v8::Local::<v8::Value>::from_handle(ctx.arg(index))
        .try_into()
        .or_else(|_| throw("TypeError", "argument has the wrong type"))
}

/// A `v8::Global<T>` argument.
pub fn global_arg<T>(ctx: &OpCtx, index: u32) -> Result<v8::Global<T>, Thrown>
where
    for<'s> v8::Local<'s, T>: TryFrom<v8::Local<'s, v8::Value>>,
{
    local_arg::<T>(ctx, index).map(|local| v8::Global::from_handle(local.handle()))
}

// --- results ---

pub trait IntoOpRet {
    /// The value as a handle, or `Err` with an exception thrown.
    fn into_ret(self) -> OpResult;
}

impl IntoOpRet for () {
    fn into_ret(self) -> OpResult {
        Ok(0)
    }
}
impl IntoOpRet for bool {
    fn into_ret(self) -> OpResult {
        // SAFETY: pushes a value.
        Ok(unsafe { smc_bool(self) })
    }
}
macro_rules! number_rets {
    ($($ty:ty),*) => {$(
        impl IntoOpRet for $ty {
            fn into_ret(self) -> OpResult {
                // SAFETY: pushes a value.
                Ok(unsafe { smc_number(self as f64) })
            }
        }
    )*};
}
number_rets!(u8, u16, u32, i32, u64, i64, usize, isize, f32, f64);

impl IntoOpRet for String {
    fn into_ret(self) -> OpResult {
        match ffi::string(&self) {
            0 => Err(Thrown),
            handle => Ok(handle),
        }
    }
}
impl IntoOpRet for Vec<u8> {
    fn into_ret(self) -> OpResult {
        // SAFETY: the shim copies the bytes.
        match unsafe { smc_uint8array(self.as_ptr(), self.len()) } {
            0 => Err(Thrown),
            handle => Ok(handle),
        }
    }
}
impl<T> IntoOpRet for v8::Local<'_, T> {
    fn into_ret(self) -> OpResult {
        Ok(self.handle())
    }
}
impl<T: IntoOpRet> IntoOpRet for Option<T> {
    fn into_ret(self) -> OpResult {
        match self {
            Some(value) => value.into_ret(),
            // SAFETY: pushes a value.
            None => Ok(unsafe { smc_null() }),
        }
    }
}
impl<T: IntoOpRet, E: JsErrorClass> IntoOpRet for Result<T, E> {
    fn into_ret(self) -> OpResult {
        match self {
            Ok(value) => value.into_ret(),
            Err(error) => throw(&error.get_class(), &error.get_message()),
        }
    }
}

/// A `#[serde]` result.
pub struct SerdeRet<T>(pub T);
impl<T: serde::Serialize> IntoOpRet for SerdeRet<T> {
    fn into_ret(self) -> OpResult {
        crate::serde_v8::to_handle(&self.0).or_else(|error| throw("TypeError", &error.to_string()))
    }
}
