//! `JsRuntime`: contexts, the event loop, timers and ES modules.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use tokio::time::{Instant, Sleep};

use crate::error::{CoreError, JsError, ModuleLoaderError};
use crate::ffi::{self, *};
use crate::ops::{throw, Extension, FromOpArg, OpCtx, OpDecl, OpResult, OpState, Thrown};
use crate::v8::{self, cstring, CALL_DEPTH};
use crate::script_cache;
use crate::ModuleSpecifier;

/// The engine's heap limit. wasm32 has 4 GiB of address space in all.
pub const HEAP_LIMIT_MB: u32 = 2048;

// deno_core's per-context embedder slots. Unused here: see v8::Context.
pub const CONTEXT_STATE_SLOT_INDEX: i32 = 1;
pub const MODULE_MAP_SLOT_INDEX: i32 = 2;

thread_local! {
    /// The runtime whose JavaScript ran last. Engine-wide hooks (new
    /// contexts, imports, promise rejections) belong to it.
    static CURRENT: RefCell<Weak<Shared>> = const { RefCell::new(Weak::new()) };
}

fn current() -> Option<Rc<Shared>> {
    CURRENT.with(|current| current.borrow().upgrade())
}

// --- module loading API ---

pub type ModuleId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionKind {
    MainModule,
    Import,
    DynamicImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleType {
    JavaScript,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestedModuleType {
    None,
    Json,
}

pub struct ModuleCodeString(String);
impl From<String> for ModuleCodeString {
    fn from(code: String) -> Self {
        ModuleCodeString(code)
    }
}
impl From<&str> for ModuleCodeString {
    fn from(code: &str) -> Self {
        ModuleCodeString(code.to_string())
    }
}
impl From<std::sync::Arc<str>> for ModuleCodeString {
    fn from(code: std::sync::Arc<str>) -> Self {
        ModuleCodeString(code.to_string())
    }
}
impl AsRef<str> for ModuleCodeString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

pub enum ModuleSourceCode {
    String(ModuleCodeString),
    Bytes(Vec<u8>),
}

pub struct ModuleSource {
    pub module_type: ModuleType,
    pub code: ModuleSourceCode,
    /// Where the source came from, when a redirect moved it.
    pub module_url_found: Option<String>,
}

impl ModuleSource {
    pub fn new<C>(module_type: ModuleType, code: ModuleSourceCode, _specifier: &ModuleSpecifier, _code_cache: Option<C>) -> Self {
        ModuleSource { module_type, code, module_url_found: None }
    }
    pub fn new_with_redirect(
        module_type: ModuleType,
        code: ModuleSourceCode,
        specifier: &ModuleSpecifier,
        specifier_found: &ModuleSpecifier,
        _code_cache: Option<()>,
    ) -> Self {
        let module_url_found = (specifier != specifier_found).then(|| specifier_found.to_string());
        ModuleSource { module_type, code, module_url_found }
    }
}

pub struct ModuleLoadOptions {
    pub is_dynamic_import: bool,
    pub is_synchronous: bool,
    pub requested_module_type: RequestedModuleType,
}

#[derive(Debug, Clone)]
pub struct ModuleLoadReferrer {
    pub specifier: ModuleSpecifier,
    pub line_number: i64,
    pub column_number: i64,
}

pub enum ModuleLoadResponse {
    Sync(Result<ModuleSource, ModuleLoaderError>),
    Async(Pin<Box<dyn Future<Output = Result<ModuleSource, ModuleLoaderError>>>>),
}

pub trait ModuleLoader {
    fn resolve(&self, specifier: &str, referrer: &str, kind: ResolutionKind) -> Result<ModuleSpecifier, ModuleLoaderError>;
    fn load(
        &self,
        module_specifier: &ModuleSpecifier,
        maybe_referrer: Option<&ModuleLoadReferrer>,
        options: ModuleLoadOptions,
    ) -> ModuleLoadResponse;
}

/// Queues work for the event loop to run inside the main realm, which is
/// how an op calls back into JavaScript after it has returned.
#[derive(Clone, Default)]
pub struct V8TaskSpawner {
    tasks: Rc<RefCell<Vec<Task>>>,
}
type Task = Box<dyn for<'s, 'i> FnOnce(&mut v8::PinScope<'s, 'i>)>;

impl V8TaskSpawner {
    pub fn spawn<F>(&self, task: F)
    where
        F: for<'s, 'i> FnOnce(&mut v8::PinScope<'s, 'i>) + 'static,
    {
        self.tasks.borrow_mut().push(Box::new(task));
    }
}

// --- runtime state ---

type Deferred = Box<dyn FnOnce() -> OpResult>;
type OpFuture = Pin<Box<dyn Future<Output = Deferred>>>;
/// An async op in flight: its promise, and how to build its result.
type PendingOp = Pin<Box<dyn Future<Output = (v8::Global<v8::Value>, Deferred)>>>;

struct Timer {
    id: u32,
    callback: v8::Global<v8::Value>,
    arg: v8::Global<v8::Value>,
    deadline: Instant,
    repeat: Option<Duration>,
    refed: bool,
}

/// The callbacks one context's bootstrap registered.
#[derive(Default)]
struct Handlers {
    unhandled_rejection: Option<v8::Global<v8::Value>>,
    handled_rejection: Option<v8::Global<v8::Value>>,
    report_exception: Option<v8::Global<v8::Value>>,
}

struct ImportRequest {
    pending: u32,
    referrer: String,
    specifier: String,
    dynamic: bool,
}

struct Module {
    object: v8::Global<v8::Value>,
    /// The promise from evaluating it, once that has started.
    evaluation: Option<v8::Global<v8::Value>>,
}

/// A native function's data: which runtime it calls into, and how.
struct Native {
    shared: Weak<Shared>,
    call: fn(&mut OpCtx) -> OpResult,
}

pub(crate) struct Shared {
    op_state: Rc<RefCell<OpState>>,
    ops: Vec<OpDecl>,
    bootstrap: &'static str,
    main_context: RefCell<Option<v8::Global<v8::Context>>>,
    loader: Option<Rc<dyn ModuleLoader>>,
    pending_ops: RefCell<FuturesUnordered<PendingOp>>,
    timers: RefCell<Vec<Timer>>,
    next_timer: Cell<u32>,
    sleep: RefCell<Option<Pin<Box<Sleep>>>>,
    handlers: RefCell<Vec<(v8::Global<v8::Value>, Handlers)>>,
    /// Promises rejected with no handler yet, with whether they were reported.
    rejections: RefCell<Vec<(v8::Global<v8::Value>, bool)>>,
    /// Reported promises that have since gained a handler, for the page to hear of.
    handled: RefCell<Vec<v8::Global<v8::Value>>>,
    imports: RefCell<Vec<ImportRequest>>,
    import_task: RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>,
    modules: RefCell<Vec<Module>>,
    modules_by_url: RefCell<HashMap<String, ModuleId>>,
    tasks: V8TaskSpawner,
}

/// Runs `f` with a fresh handle scope inside `global`'s realm.
fn in_realm<R>(global: H, f: impl FnOnce() -> R) -> R {
    // SAFETY: the realm is left and the handles released in reverse order.
    unsafe {
        let top = smc_top();
        let realm = smc_enter(global);
        let result = f();
        smc_leave(realm);
        smc_truncate(top);
        result
    }
}

fn set(object: H, name: &str, value: H) {
    // SAFETY: the handles are live.
    unsafe { smc_set(object, ffi::string(name), value) };
}

impl Shared {
    fn enter(self: &Rc<Self>) {
        CURRENT.with(|current| *current.borrow_mut() = Rc::downgrade(self));
    }

    fn main_context(&self) -> v8::Global<v8::Context> {
        self.main_context.borrow().clone().expect("runtime has a main context")
    }

    fn main(&self) -> H {
        let main = self.main_context.borrow();
        // SAFETY: the slot is live while the runtime is.
        main.as_ref().map_or(0, v8::ToLocal::to_handle)
    }

    fn function(self: &Rc<Self>, name: &str, call: fn(&mut OpCtx) -> OpResult) -> H {
        // Leaked: a function object can outlive the runtime that made it.
        let native = Box::into_raw(Box::new(Native { shared: Rc::downgrade(self), call }));
        // SAFETY: the shim copies the name and keeps the pointer.
        unsafe { smc_function(cstring(name).as_ptr(), 0, native as *mut c_void) }
    }

    /// A new context holding `Deno.core` and the evaluated bootstrap.
    /// `with_ops` fills the op table, which only the main context starts with.
    fn new_context(self: &Rc<Self>, with_ops: bool) -> Result<H, CoreError> {
        // SAFETY: pushes the new global object.
        let global = unsafe { smc_new_context() };
        if global == 0 {
            return Err(JsError::take_pending());
        }
        in_realm(global, || {
            // SAFETY: the handles are live.
            let (core, ops) = unsafe { (smc_object(), smc_object()) };
            set(core, "ops", ops);
            set(core, "createTimer", self.function("createTimer", core_create_timer));
            set(core, "cancelTimer", self.function("cancelTimer", core_cancel_timer));
            set(core, "setUnhandledPromiseRejectionHandler", self.function("setUnhandledPromiseRejectionHandler", core_set_unhandled));
            set(core, "setHandledPromiseRejectionHandler", self.function("setHandledPromiseRejectionHandler", core_set_handled));
            set(core, "setReportExceptionCallback", self.function("setReportExceptionCallback", core_set_report));
            set(core, "serialize", self.function("serialize", core_serialize));
            set(core, "deserialize", self.function("deserialize", core_deserialize));
            set(core, "__class", self.function("__class", core_class));
            // SAFETY: the handles are live.
            let deno = unsafe { smc_object() };
            set(deno, "core", core);
            set(global, "Deno", deno);
            let prelude = compile(CORE_PRELUDE, "<obscura:core>", 1);
            // SAFETY: the handle is a compiled script, when non-zero.
            if prelude == 0 || unsafe { smc_run(prelude) } == 0 {
                return Err(JsError::take_pending());
            }
            if !self.bootstrap.is_empty() {
                let script = compile(self.bootstrap, "<obscura:bootstrap>", 1);
                // SAFETY: the handle is a compiled script, when non-zero.
                if script == 0 || unsafe { smc_run(script) } == 0 {
                    return Err(JsError::take_pending());
                }
            }
            if with_ops {
                set(ops, "op_decode", self.function("op_decode", op_decode));
                set(ops, "op_try_close", self.function("op_try_close", op_try_close));
                for op in &self.ops {
                    set(ops, op.name, self.function(op.name, op.call));
                }
            }
            Ok(())
        })?;
        Ok(global)
    }

    pub(crate) fn spawn_op(self: &Rc<Self>, future: OpFuture) -> OpResult {
        // SAFETY: pushes the promise.
        let promise = unsafe { smc_promise_new() };
        if promise == 0 {
            return Err(Thrown);
        }
        let global = v8::Global::from_handle(promise);
        self.pending_ops.borrow_mut().push(Box::pin(async move { (global, future.await) }));
        Ok(promise)
    }

    fn handler(&self, global: H, pick: impl Fn(&Handlers) -> Option<&v8::Global<v8::Value>>) -> Option<v8::Global<v8::Value>> {
        let handlers = self.handlers.borrow();
        handlers.iter().find(|(context, _)| context == &v8::Local::<v8::Value>::from_handle(global)).and_then(|(_, h)| pick(h).cloned())
    }

    fn set_handler(&self, global: H, update: impl FnOnce(&mut Handlers)) {
        let mut handlers = self.handlers.borrow_mut();
        let found = handlers.iter().position(|(context, _)| context == &v8::Local::<v8::Value>::from_handle(global));
        let index = found.unwrap_or_else(|| {
            handlers.push((v8::Global::from_handle(global), Handlers::default()));
            handlers.len() - 1
        });
        update(&mut handlers[index].1);
    }

    /// Hands an exception to the context's report callback. `Err` when there
    /// is none, or it threw.
    fn report(&self, global: H, exception: H) -> Result<(), CoreError> {
        let Some(callback) = self.handler(global, |h| h.report_exception.as_ref()) else {
            return Err(Box::new(JsError::from_handle(exception)));
        };
        callback.with(|callback| {
            // SAFETY: the handles are live.
            unsafe {
                let argv = [exception];
                if smc_call(callback, smc_undefined(), argv.as_ptr(), 1) == 0 {
                    return Err(JsError::take_pending());
                }
            }
            Ok(())
        })
    }

    /// Settles the promises of finished async ops. True when any did.
    fn poll_ops(&self, cx: &mut Context<'_>) -> bool {
        let mut progressed = false;
        loop {
            let next = self.pending_ops.borrow_mut().poll_next_unpin(cx);
            let Poll::Ready(Some((promise, make))) = next else { break };
            progressed = true;
            promise.with(|promise| {
                // SAFETY: the promise's global is entered to build its result.
                let global = unsafe { smc_global_of(promise) };
                in_realm(global, || {
                    // SAFETY: the handles are live.
                    unsafe {
                        match make() {
                            Ok(value) => {
                                let value = if value == 0 { smc_undefined() } else { value };
                                smc_promise_settle(promise, value, false);
                            }
                            Err(Thrown) => {
                                let error = smc_exception_take();
                                smc_promise_settle(promise, error, true);
                            }
                        }
                    }
                });
            });
        }
        progressed
    }

    /// Runs the timers that are due. True when any ran.
    fn run_timers(&self) -> Result<bool, CoreError> {
        let mut progressed = false;
        // Only the timers that exist now: one a callback sets, even for no
        // delay, waits for the next pass, or a timer that re-arms itself
        // would keep this loop from ever returning.
        let newest = self.next_timer.get();
        let now = Instant::now();
        loop {
            let due = {
                let mut timers = self.timers.borrow_mut();
                let next = timers
                    .iter()
                    .enumerate()
                    .filter(|(_, timer)| timer.deadline <= now && timer.id <= newest)
                    .min_by_key(|(_, timer)| (timer.deadline, timer.id))
                    .map(|(index, _)| index);
                let Some(index) = next else { break };
                match timers[index].repeat {
                    Some(interval) => {
                        timers[index].deadline = now + interval.max(Duration::from_millis(1));
                        (timers[index].callback.clone(), timers[index].arg.clone())
                    }
                    None => {
                        let timer = timers.swap_remove(index);
                        (timer.callback, timer.arg)
                    }
                }
            };
            progressed = true;
            let (callback, arg) = due;
            callback.with(|callback| {
                // SAFETY: the callback runs in the realm that created it.
                let global = unsafe { smc_global_of(callback) };
                in_realm(global, || {
                    // SAFETY: the handles are live.
                    unsafe {
                        let argv = [v8::ToLocal::to_handle(&arg)];
                        if smc_call(callback, smc_undefined(), argv.as_ptr(), 1) == 0 {
                            let exception = smc_exception_take();
                            self.report(global, exception)?;
                        }
                        smc_run_jobs();
                    }
                    Ok::<(), CoreError>(())
                })
            })?;
        }
        Ok(progressed)
    }

    /// Reports the promises still rejected and unhandled after a turn, and
    /// the reported ones that gained a handler during it.
    fn report_rejections(&self) -> Result<(), CoreError> {
        for promise in std::mem::take(&mut *self.handled.borrow_mut()) {
            promise.with(|promise| {
                // SAFETY: the handles are live.
                let global = unsafe { smc_global_of(promise) };
                let Some(handler) = self.handler(global, |h| h.handled_rejection.as_ref()) else { return };
                in_realm(global, || {
                    handler.with(|handler| {
                        // SAFETY: the handles are live; a handler that throws is ignored.
                        unsafe {
                            let argv = [promise, smc_promise_result(promise)];
                            if smc_call(handler, smc_undefined(), argv.as_ptr(), 2) == 0 {
                                smc_exception_clear();
                            }
                            smc_run_jobs();
                        }
                    })
                });
            });
        }
        loop {
            let next = {
                let mut rejections = self.rejections.borrow_mut();
                let Some(entry) = rejections.iter_mut().find(|(_, reported)| !reported) else { break };
                entry.1 = true;
                entry.0.clone()
            };
            next.with(|promise| {
                // SAFETY: the handles are live.
                let (global, reason) = unsafe { (smc_global_of(promise), smc_promise_result(promise)) };
                let Some(handler) = self.handler(global, |h| h.unhandled_rejection.as_ref()) else {
                    return Err(Box::new(JsError::from_handle(reason)));
                };
                in_realm(global, || {
                    handler.with(|handler| {
                        // SAFETY: the handles are live.
                        unsafe {
                            let argv = [promise, reason];
                            let handled = smc_call(handler, smc_undefined(), argv.as_ptr(), 2);
                            if handled == 0 {
                                return Err(JsError::take_pending());
                            }
                            if !smc_to_bool(handled) {
                                return Err(Box::new(JsError::from_handle(reason)));
                            }
                            smc_run_jobs();
                        }
                        Ok::<(), CoreError>(())
                    })
                })
            })?;
        }
        // A reported promise is kept only to tell the page if a handler arrives later.
        let mut rejections = self.rejections.borrow_mut();
        if rejections.len() > 256 {
            let excess = rejections.len() - 256;
            rejections.drain(..excess);
        }
        Ok(())
    }

    // --- modules ---

    fn register(&self, url: &str, module: H) -> ModuleId {
        let mut modules = self.modules.borrow_mut();
        modules.push(Module { object: v8::Global::from_handle(module), evaluation: None });
        let id = modules.len() - 1;
        self.modules_by_url.borrow_mut().insert(url.to_string(), id);
        id
    }

    fn module(&self, id: ModuleId) -> H {
        // SAFETY: the slot is live while the runtime is.
        v8::ToLocal::to_handle(&self.modules.borrow()[id].object)
    }

    async fn fetch(&self, specifier: &ModuleSpecifier, referrer: Option<&str>, dynamic: bool) -> Result<ModuleSource, ModuleLoaderError> {
        let loader = self.loader.as_ref().ok_or_else(|| ModuleLoaderError::generic("no module loader"))?;
        let referrer = referrer.and_then(|r| ModuleSpecifier::parse(r).ok()).map(|specifier| ModuleLoadReferrer {
            specifier,
            line_number: 1,
            column_number: 1,
        });
        let options = ModuleLoadOptions {
            is_dynamic_import: dynamic,
            is_synchronous: false,
            requested_module_type: RequestedModuleType::None,
        };
        match loader.load(specifier, referrer.as_ref(), options) {
            ModuleLoadResponse::Sync(result) => result,
            ModuleLoadResponse::Async(future) => future.await,
        }
    }

    /// Compiles a module's source in the main realm and registers it.
    fn compile_module(&self, url: &str, source: ModuleSource) -> Result<ModuleId, H> {
        let code = match &source.code {
            ModuleSourceCode::String(code) => code.as_ref().to_string(),
            ModuleSourceCode::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        };
        let found = source.module_url_found.as_deref().unwrap_or(url);
        // SAFETY: the shim copies the text; a failure leaves the exception to take.
        unsafe {
            let cached = script_cache::lookup("module", found, &code);
            let module = smc_compile_module(
                code.as_ptr() as *const c_char,
                code.len(),
                cstring(found).as_ptr(),
                cached.bytes.as_ptr(),
                cached.bytes.len(),
                cached.slot,
            );
            if module == 0 {
                return Err(smc_exception_take());
            }
            let id = self.register(url, module);
            if found != url {
                self.modules_by_url.borrow_mut().insert(found.to_string(), id);
            }
            Ok(id)
        }
    }

    /// Answers every import the engine has asked for, fetching what is new.
    ///
    /// The engine loads a static import's own imports itself, by asking for
    /// them here. It expects a dynamically imported module to arrive with its
    /// graph already loaded, so those are loaded first and answered once the
    /// load settles.
    async fn serve_imports(self: Rc<Self>) {
        // Dynamic imports whose graphs are loading: (request, module, load promise).
        let mut loading: Vec<(u32, ModuleId, v8::Global<v8::Value>)> = Vec::new();
        loop {
            let request = {
                let mut imports = self.imports.borrow_mut();
                (!imports.is_empty()).then(|| imports.remove(0))
            };
            let Some(request) = request else {
                if loading.is_empty() {
                    break;
                }
                // Nothing left to fetch: every load has settled, or never will.
                self.enter();
                in_realm(self.main(), || {
                    for (pending, id, promise) in loading.drain(..) {
                        // SAFETY: the handles are live.
                        unsafe {
                            smc_run_jobs();
                            let promise = v8::ToLocal::to_handle(&promise);
                            match smc_promise_state(promise) {
                                1 => smc_module_finish(pending, self.module(id)),
                                2 => smc_module_fail(pending, smc_promise_result(promise)),
                                _ => smc_module_fail(pending, smc_new_error(1, ffi::string("module graph did not finish loading"))),
                            };
                            smc_exception_clear();
                            smc_run_jobs();
                        }
                    }
                });
                // Finishing a load can queue more imports.
                continue;
            };
            let kind = if request.dynamic { ResolutionKind::DynamicImport } else { ResolutionKind::Import };
            let resolved = match &self.loader {
                Some(loader) => loader.resolve(&request.specifier, &request.referrer, kind),
                None => Err(ModuleLoaderError::generic("no module loader")),
            };
            let outcome = match resolved {
                Err(error) => Err(error.to_string()),
                Ok(url) => {
                    let known = self.modules_by_url.borrow().get(url.as_str()).copied();
                    match known {
                        Some(id) => Ok(Ok(id)),
                        None => match self.fetch(&url, Some(&request.referrer), request.dynamic).await {
                            Ok(source) => Ok(in_realm(self.main(), || self.compile_module(url.as_str(), source).map_err(v8::Global::<v8::Value>::from_handle))),
                            Err(error) => Err(error.to_string()),
                        },
                    }
                }
            };
            self.enter();
            in_realm(self.main(), || {
                // SAFETY: the handles are live.
                unsafe {
                    match outcome {
                        Ok(Ok(id)) if request.dynamic => match smc_module_load(self.module(id)) {
                            0 => {
                                smc_module_fail(request.pending, smc_exception_take());
                            }
                            promise => loading.push((request.pending, id, v8::Global::from_handle(promise))),
                        },
                        Ok(Ok(id)) => {
                            smc_module_finish(request.pending, self.module(id));
                        }
                        Ok(Err(exception)) => {
                            smc_module_fail(request.pending, v8::ToLocal::to_handle(&exception));
                        }
                        Err(message) => {
                            smc_module_fail(request.pending, smc_new_error(1, ffi::string(&message)));
                        }
                    };
                    smc_exception_clear();
                    smc_run_jobs();
                }
            });
        }
    }
}

/// Compiles a classic script in the current realm.
pub(crate) fn compile(source: &str, url: &str, line: u32) -> H {
    let cached = script_cache::lookup("script", url, source);
    // SAFETY: the shim keeps neither buffer: the source is compiled at once.
    unsafe {
        smc_compile(
            source.as_ptr() as *const c_char,
            source.len(),
            cstring(url).as_ptr(),
            line,
            cached.bytes.as_ptr(),
            cached.bytes.len(),
            cached.slot,
        )
    }
}

/// A new context for the current runtime, with its bootstrap run.
pub(crate) fn new_bootstrapped_context() -> Option<H> {
    current()?.new_context(false).ok()
}

// --- Deno.core functions ---

/// The type predicates of `Deno.core`, over one native classifier.
const CORE_PRELUDE: &str = r#"(function (core) {
  const kind = core.__class;
  delete core.__class;
  const is = (tag) => (value) => kind(value) === tag;
  const branded = (method) => (value) => {
    try { method.call(value, {}); return true; } catch (_) { return false; }
  };
  core.isDate = is(1);
  core.isRegExp = is(2);
  core.isMap = is(3);
  core.isSet = is(4);
  core.isPromise = is(5);
  core.isNativeError = is(6);
  core.isBoxedPrimitive = is(7);
  core.isAnyArrayBuffer = is(8);
  core.isArrayBufferView = is(9);
  core.isProxy = is(10);
  core.isWeakMap = branded(WeakMap.prototype.has);
  core.isWeakSet = branded(WeakSet.prototype.has);
  const tag = Object.prototype.toString;
  core.isModuleNamespaceObject = (value) =>
    value !== null && typeof value === "object" && Object.getPrototypeOf(value) === null && tag.call(value) === "[object Module]";
})(Deno.core)"#;

fn core_class(ctx: &mut OpCtx) -> OpResult {
    // SAFETY: the handle is live.
    Ok(unsafe { smc_number(smc_class(ctx.arg(0)) as f64) })
}

/// `serialize(value)`: the value's structured clone, as a Uint8Array.
fn core_serialize(ctx: &mut OpCtx) -> OpResult {
    let (mut data, mut len) = (std::ptr::null_mut(), 0usize);
    // SAFETY: the shim writes a malloc'd buffer of `len` bytes on success.
    unsafe {
        if !smc_serialize(ctx.arg(0), &mut data, &mut len) {
            return Err(Thrown);
        }
        let bytes = smc_uint8array(data, len);
        smc_free(data as *mut c_void);
        if bytes == 0 { Err(Thrown) } else { Ok(bytes) }
    }
}

fn core_deserialize(ctx: &mut OpCtx) -> OpResult {
    let bytes = Vec::<u8>::from_arg(ctx, 0)?;
    // SAFETY: the shim copies the bytes.
    match unsafe { smc_deserialize(bytes.as_ptr(), bytes.len()) } {
        0 => Err(Thrown),
        value => Ok(value),
    }
}

// --- deno_core's own ops that obscura's bootstrap calls ---

/// UTF-8 bytes to a string, without a byte order mark.
fn op_decode(ctx: &mut OpCtx) -> OpResult {
    let bytes = Vec::<u8>::from_arg(ctx, 0)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    crate::ops::IntoOpRet::into_ret(String::from_utf8_lossy(bytes).into_owned())
}

/// Closes a resource, if it is still open.
fn op_try_close(ctx: &mut OpCtx) -> OpResult {
    let rid = u32::from_arg(ctx, 0)?;
    let resource = ctx.state.borrow_mut().resource_table.take_any(rid);
    if let Ok(resource) = resource {
        resource.close();
    }
    Ok(0)
}

fn core_create_timer(ctx: &mut OpCtx) -> OpResult {
    // Clamped as browsers clamp it, which also keeps the deadline in range.
    let delay = f64::from_arg(ctx, 1)?;
    let delay = Duration::from_millis(if delay.is_nan() { 0 } else { delay.clamp(0.0, u32::MAX as f64) as u64 });
    let repeat = bool::from_arg(ctx, 3)?;
    // SAFETY: the handle is live.
    let refed = unsafe { smc_kind(ctx.arg(4)) } == 0 || bool::from_arg(ctx, 4)?;
    let id = ctx.shared.next_timer.get() + 1;
    ctx.shared.next_timer.set(id);
    ctx.shared.timers.borrow_mut().push(Timer {
        id,
        callback: v8::Global::from_handle(ctx.arg(0)),
        arg: v8::Global::from_handle(ctx.arg(2)),
        deadline: Instant::now() + delay,
        repeat: repeat.then_some(delay),
        refed,
    });
    // SAFETY: pushes a value.
    Ok(unsafe { smc_number(id as f64) })
}

fn core_cancel_timer(ctx: &mut OpCtx) -> OpResult {
    let id = u32::from_arg(ctx, 0)?;
    ctx.shared.timers.borrow_mut().retain(|timer| timer.id != id);
    Ok(0)
}

fn set_handler(ctx: &mut OpCtx, update: impl FnOnce(&mut Handlers, v8::Global<v8::Value>)) -> OpResult {
    let callback = v8::Global::from_handle(ctx.arg(0));
    // SAFETY: a native call runs inside the calling realm.
    let global = unsafe { smc_current_global() };
    ctx.shared.set_handler(global, |handlers| update(handlers, callback));
    Ok(0)
}
fn core_set_unhandled(ctx: &mut OpCtx) -> OpResult {
    set_handler(ctx, |handlers, callback| handlers.unhandled_rejection = Some(callback))
}
fn core_set_handled(ctx: &mut OpCtx) -> OpResult {
    set_handler(ctx, |handlers, callback| handlers.handled_rejection = Some(callback))
}
fn core_set_report(ctx: &mut OpCtx) -> OpResult {
    set_handler(ctx, |handlers, callback| handlers.report_exception = Some(callback))
}

// --- calls from the shim ---

#[no_mangle]
extern "C" fn smc_rs_call(data: *mut c_void, this: H, argv: H, argc: u32, ret: *mut H) -> bool {
    // SAFETY: `data` is the leaked `Native` this function object was made with.
    let native = unsafe { &*(data as *const Native) };
    let Some(shared) = native.shared.upgrade() else {
        let _ = throw::<()>("Error", "the page this function belongs to is gone");
        return false;
    };
    let previous = CURRENT.with(|current| current.replace(Rc::downgrade(&shared)));
    CALL_DEPTH.set(CALL_DEPTH.get() + 1);
    let mut ctx = OpCtx { this, argv, argc, state: shared.op_state.clone(), shared };
    let result = (native.call)(&mut ctx);
    CALL_DEPTH.set(CALL_DEPTH.get() - 1);
    CURRENT.with(|current| *current.borrow_mut() = previous);
    match result {
        Ok(handle) => {
            // SAFETY: `ret` is the shim's out parameter.
            unsafe { *ret = handle };
            // An exception the op left pending propagates to its caller.
            // SAFETY: reads the pending-exception flag.
            !unsafe { smc_exception_pending() }
        }
        Err(Thrown) => false,
    }
}

#[no_mangle]
extern "C" fn smc_rs_module_request(pending: u32, referrer_private: H, specifier: H, dynamic: bool) {
    let Some(shared) = current() else { return };
    let referrer = if referrer_private == 0 { String::new() } else { ffi::to_string(referrer_private).unwrap_or_default() };
    let specifier = ffi::to_string(specifier).unwrap_or_default();
    shared.imports.borrow_mut().push(ImportRequest { pending, referrer, specifier, dynamic });
}

#[no_mangle]
extern "C" fn smc_rs_promise_rejection(promise: H, handled: bool) {
    let Some(shared) = current() else { return };
    let local = v8::Local::<v8::Value>::from_handle(promise);
    let mut rejections = shared.rejections.borrow_mut();
    let known = rejections.iter().position(|(entry, _)| entry == &local);
    if !handled {
        if known.is_none() {
            rejections.push((v8::Global::from_handle(promise), false));
        }
        return;
    }
    let Some(index) = known else { return };
    let (entry, reported) = rejections.remove(index);
    // The page was told it went unhandled, so it is told a handler arrived:
    // from the event loop, as this runs in the middle of `then`.
    if reported {
        shared.handled.borrow_mut().push(entry);
    }
}

// --- JsRuntime ---

#[derive(Default)]
pub struct RuntimeOptions {
    pub extensions: Vec<Extension>,
    pub module_loader: Option<Rc<dyn ModuleLoader>>,
    /// The bootstrap script's source: see the crate docs.
    pub startup_snapshot: Option<&'static [u8]>,
}

#[derive(Default, Clone, Copy)]
pub struct PollEventLoopOptions {
    pub wait_for_inspector: bool,
    pub pump_v8_message_loop: bool,
}

pub struct JsRuntime {
    shared: Rc<Shared>,
    isolate: v8::OwnedIsolate,
}

impl Drop for JsRuntime {
    fn drop(&mut self) {
        script_cache::flush();
    }
}

impl JsRuntime {
    pub fn new(options: RuntimeOptions) -> Self {
        // SAFETY: initializes the engine once.
        assert!(unsafe { smc_init(HEAP_LIMIT_MB) }, "SpiderMonkey failed to initialize");
        let bootstrap = options.startup_snapshot.map_or("", |source| std::str::from_utf8(source).expect("bootstrap source is UTF-8"));
        let shared = Rc::new(Shared {
            op_state: Rc::new(RefCell::new(OpState::default())),
            ops: options.extensions.iter().flat_map(|extension| extension.ops.iter().copied()).collect(),
            bootstrap,
            main_context: RefCell::new(None),
            loader: options.module_loader,
            pending_ops: RefCell::new(FuturesUnordered::new()),
            timers: RefCell::new(Vec::new()),
            next_timer: Cell::new(0),
            sleep: RefCell::new(None),
            handlers: RefCell::new(Vec::new()),
            rejections: RefCell::new(Vec::new()),
            handled: RefCell::new(Vec::new()),
            imports: RefCell::new(Vec::new()),
            import_task: RefCell::new(None),
            modules: RefCell::new(Vec::new()),
            modules_by_url: RefCell::new(HashMap::new()),
            tasks: V8TaskSpawner::default(),
        });
        shared.op_state.borrow_mut().put(shared.tasks.clone());
        shared.enter();
        // SAFETY: the stack is restored once the context is held globally.
        unsafe {
            let top = smc_top();
            let context = shared.new_context(true).unwrap_or_else(|error| panic!("bootstrap failed: {error}"));
            *shared.main_context.borrow_mut() = Some(v8::Global::from_handle(context));
            smc_truncate(top);
        }
        JsRuntime { shared, isolate: v8::OwnedIsolate::new() }
    }

    pub fn v8_isolate(&mut self) -> &mut v8::OwnedIsolate {
        self.shared.enter();
        &mut self.isolate
    }

    pub fn main_context(&self) -> v8::Global<v8::Context> {
        self.shared.main_context()
    }

    pub fn op_state(&self) -> Rc<RefCell<OpState>> {
        self.shared.op_state.clone()
    }

    /// There is no heap-limit callback to hook: the engine reports
    /// allocation failure as an out-of-memory exception instead.
    pub fn add_near_heap_limit_callback<C: FnMut(usize, usize) -> usize + 'static>(&mut self, _callback: C) {}

    pub fn remove_near_heap_limit_callback(&mut self, _heap_limit: usize) {}

    pub fn execute_script(&mut self, name: impl AsRef<str>, source: impl AsRef<str>) -> Result<v8::Global<v8::Value>, CoreError> {
        self.shared.enter();
        in_realm(self.shared.main(), || {
            let script = compile(source.as_ref(), name.as_ref(), 1);
            // SAFETY: the handle is a compiled script, when non-zero.
            let value = if script == 0 { 0 } else { unsafe { smc_run(script) } };
            if value == 0 {
                return Err(JsError::take_pending());
            }
            Ok(v8::Global::from_handle(value))
        })
    }

    pub fn poll_event_loop(&mut self, cx: &mut Context<'_>, _options: PollEventLoopOptions) -> Poll<Result<(), CoreError>> {
        let shared = self.shared.clone();
        shared.enter();
        let main = shared.main();
        loop {
            let mut progressed = false;
            // SAFETY: runs queued jobs in the main realm.
            in_realm(main, || unsafe { smc_run_jobs() });

            progressed |= shared.poll_ops(cx);

            let tasks = std::mem::take(&mut *shared.tasks.tasks.borrow_mut());
            for task in tasks {
                progressed = true;
                let mut scope = v8::PinnedRef::root_in(&mut self.isolate, self.shared.main_context());
                task(&mut scope);
            }

            // Imports the engine asked for, one task at a time.
            if shared.import_task.borrow().is_none() && !shared.imports.borrow().is_empty() {
                *shared.import_task.borrow_mut() = Some(Box::pin(shared.clone().serve_imports()));
            }
            let task = shared.import_task.borrow_mut().take();
            if let Some(mut task) = task {
                match task.as_mut().poll(cx) {
                    Poll::Ready(()) => progressed = true,
                    Poll::Pending => *shared.import_task.borrow_mut() = Some(task),
                }
            }

            match shared.run_timers() {
                Ok(ran) => progressed |= ran,
                Err(error) => return Poll::Ready(Err(error)),
            }
            if let Err(error) = shared.report_rejections() {
                return Poll::Ready(Err(error));
            }
            if progressed {
                // One pass a poll: the caller gets control back between
                // passes, to stop a page that never goes idle when its time
                // is up.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }

            // Idle for now: wake for the next refed timer, if nothing else will.
            let next = shared.timers.borrow().iter().filter(|timer| timer.refed).map(|timer| timer.deadline).min();
            let busy = !shared.pending_ops.borrow().is_empty() || shared.import_task.borrow().is_some();
            let Some(deadline) = next else {
                return if busy { Poll::Pending } else { Poll::Ready(Ok(())) };
            };
            let mut sleep = shared.sleep.borrow_mut();
            match sleep.as_mut() {
                Some(sleep) => sleep.as_mut().reset(deadline),
                None => *sleep = Some(Box::pin(tokio::time::sleep_until(deadline))),
            }
            if sleep.as_mut().expect("just set").as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
        }
    }

    pub async fn run_event_loop(&mut self, options: PollEventLoopOptions) -> Result<(), CoreError> {
        std::future::poll_fn(|cx| self.poll_event_loop(cx, options)).await
    }

    // --- modules ---

    /// Loads a module graph: fetches and compiles the root, then answers the
    /// engine's import requests until the graph is complete, and links it.
    async fn load_graph(&mut self, specifier: &ModuleSpecifier, code: Option<String>) -> Result<ModuleId, CoreError> {
        let shared = self.shared.clone();
        shared.enter();
        let url = specifier.as_str();
        // A module is loaded once: one that arrived as another's import is
        // the same module when asked for as a root. Inline code is not
        // shared, as each inline script is its own module under the page's URL.
        if code.is_none() {
            let known = shared.modules_by_url.borrow().get(url).copied();
            if let Some(id) = known {
                return Ok(id);
            }
        }
        let source = match code {
            Some(code) => ModuleSource { module_type: ModuleType::JavaScript, code: ModuleSourceCode::String(code.into()), module_url_found: None },
            None => {
                let resolved = match &shared.loader {
                    Some(loader) => loader.resolve(url, ".", ResolutionKind::MainModule).map_err(|error| error.to_string()),
                    None => Ok(specifier.clone()),
                };
                let resolved = resolved.map_err(load_error)?;
                shared.fetch(&resolved, None, false).await.map_err(|error| load_error(error.to_string()))?
            }
        };
        shared.enter();
        let main = shared.main();
        let (id, promise) = in_realm(main, || {
            let id = shared.compile_module(url, source).map_err(|exception| Box::new(JsError::from_handle(exception)))?;
            // SAFETY: the handle is the module just compiled.
            let promise = unsafe { smc_module_load(shared.module(id)) };
            if promise == 0 {
                return Err(JsError::take_pending());
            }
            Ok((id, v8::Global::<v8::Value>::from_handle(promise)))
        })?;
        loop {
            shared.clone().serve_imports().await;
            shared.enter();
            // SAFETY: the handles are live.
            let state = in_realm(main, || unsafe {
                smc_run_jobs();
                promise.with(|promise| (smc_promise_state(promise), JsError::from_handle(smc_promise_result(promise))))
            });
            match state {
                (0, _) if shared.imports.borrow().is_empty() => return Err(load_error("module graph did not finish loading".into())),
                (0, _) => continue,
                (2, error) => return Err(Box::new(error)),
                _ => break,
            }
        }
        // SAFETY: the graph is loaded.
        in_realm(main, || if unsafe { smc_module_link(shared.module(id)) } { Ok(id) } else { Err(JsError::take_pending()) })
    }

    pub async fn load_side_es_module(&mut self, specifier: &ModuleSpecifier) -> Result<ModuleId, CoreError> {
        self.load_graph(specifier, None).await
    }

    pub async fn load_side_es_module_from_code(&mut self, specifier: &ModuleSpecifier, code: impl AsRef<str>) -> Result<ModuleId, CoreError> {
        let code = code.as_ref().to_string();
        self.load_graph(specifier, Some(code)).await
    }

    pub async fn load_main_es_module(&mut self, specifier: &ModuleSpecifier) -> Result<ModuleId, CoreError> {
        self.load_graph(specifier, None).await
    }

    /// Starts evaluating a module. The future completes, as the event loop
    /// runs, when the evaluation promise settles.
    pub fn mod_evaluate(&mut self, id: ModuleId) -> impl Future<Output = Result<(), CoreError>> {
        let shared = self.shared.clone();
        shared.enter();
        let main = shared.main();
        let started: Result<v8::Global<v8::Value>, CoreError> = in_realm(main, || {
            let existing = shared.modules.borrow()[id].evaluation.clone();
            if let Some(promise) = existing {
                return Ok(promise);
            }
            // SAFETY: the handle is a linked module.
            let promise = unsafe { smc_module_evaluate(shared.module(id)) };
            if promise == 0 {
                return Err(JsError::take_pending());
            }
            let promise = v8::Global::from_handle(promise);
            shared.modules.borrow_mut()[id].evaluation = Some(promise.clone());
            // SAFETY: runs the jobs evaluation queued.
            unsafe { smc_run_jobs() };
            Ok(promise)
        });
        let mut started = Some(started);
        std::future::poll_fn(move |cx| {
            let promise = match started.take() {
                Some(Ok(promise)) => promise,
                Some(Err(error)) => return Poll::Ready(Err(error)),
                None => return Poll::Pending,
            };
            // 0 pending, 1 fulfilled, 2 rejected; 1 too when evaluation
            // finished synchronously and returned no promise.
            // SAFETY: the handles are live.
            let state = in_realm(main, || promise.with(|promise| unsafe { if smc_is_promise(promise) { smc_promise_state(promise) } else { 1 } }));
            match state {
                1 => Poll::Ready(Ok(())),
                // SAFETY: the handle is a settled promise.
                2 => Poll::Ready(Err(in_realm(main, || promise.with(|promise| Box::new(JsError::from_handle(unsafe { smc_promise_result(promise) })))))),
                _ => {
                    // Polled alongside the event loop, whose wakers cover this too.
                    let _ = cx;
                    started = Some(Ok(promise));
                    Poll::Pending
                }
            }
        })
    }

    pub fn get_module_namespace(&mut self, id: ModuleId) -> Result<v8::Global<v8::Object>, CoreError> {
        let shared = self.shared.clone();
        in_realm(shared.main(), || {
            // SAFETY: the handle is a module.
            match unsafe { smc_module_namespace(shared.module(id)) } {
                0 => Err(JsError::take_pending()),
                namespace => Ok(v8::Global::from_handle(namespace)),
            }
        })
    }
}

fn load_error(message: String) -> CoreError {
    Box::new(JsError { message: Some(message.clone()), exception_message: message, ..Default::default() })
}
