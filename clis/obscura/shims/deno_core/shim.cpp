// C ABI over SpiderMonkey's JSAPI for the deno_core stand-in (src/lib.rs).
//
// Values cross the boundary as handles: indices into LOCALS, a GC-traced
// stack the Rust side truncates when a handle scope ends (as V8's handle
// scopes do). 0 means "no value"; a function that can throw returns 0 or
// false and leaves the exception pending on the context. GLOBALS holds the
// persistent handles (v8::Global).
#include <cstdlib>
#include <cstring>
#include <vector>

#include <jsapi.h>
#include <jsfriendapi.h>
#include <js/Array.h>
#include <js/ArrayBuffer.h>
#include <js/CharacterEncoding.h>
#include <js/CompilationAndEvaluation.h>
#include <js/Equality.h>
#include <js/Conversions.h>
#include <js/Exception.h>
#include <js/GCVector.h>
#include <js/Initialization.h>
#include <js/JSON.h>
#include <js/MemoryFunctions.h>
#include <js/Modules.h>
#include <js/Promise.h>
#include <js/PropertyAndElement.h>
#include <js/Realm.h>
#include <js/Proxy.h>
#include <js/SharedArrayBuffer.h>
#include <js/SourceText.h>
#include <js/StructuredClone.h>
#include <js/WeakMap.h>
#include <string>
#include <utility>
#include <js/experimental/TypedData.h>
#include <js/BuildId.h>
#include <js/MemoryCallbacks.h>
#include <cstdio>
#include <js/Transcoding.h>
#include <js/experimental/JSStencil.h>

typedef uint32_t H;

extern "C" {
// Implemented in Rust.
bool smc_rs_call(void *data, H this_h, H argv, uint32_t argc, H *ret);
void smc_rs_module_request(uint32_t pending, H referrer_private, H specifier, bool dynamic);
void smc_rs_promise_rejection(H promise, bool handled);
}

using ValueVec = JS::GCVector<JS::Value, 0, js::SystemAllocPolicy>;

static JSContext *CX;
static JS::PersistentRooted<ValueVec> *LOCALS;
static JS::PersistentRooted<ValueVec> *GLOBALS;
static std::vector<uint32_t> FREE_GLOBALS;
static JS::PersistentRootedObject *FIRST_GLOBAL;

struct PendingImport {
  JS::PersistentRootedScript referrer;
  JS::PersistentRootedObject request;
  JS::PersistentRootedValue payload;
  PendingImport(JSContext *cx) : referrer(cx), request(cx), payload(cx) {}
};
static std::vector<PendingImport *> IMPORTS;
static std::vector<JS::PersistentRootedScript *> SCRIPTS;
static std::vector<std::pair<std::string, JS::PersistentRootedObject *>> PRIVATES;

static JSClass global_class = {"Window", JSCLASS_GLOBAL_FLAGS, &JS::DefaultGlobalClassOps};

static H push(const JS::Value &v) {
  if (!LOCALS->append(v)) abort();
  return LOCALS->length() - 1;
}
static inline JS::Value val(H h) { return (*LOCALS)[h]; }
static JSObject *obj(H h) {
  JS::Value v = val(h);
  return v.isObject() ? &v.toObject() : nullptr;
}
static bool type_error(const char *msg) {
  JS_ReportErrorUTF8(CX, "%s", msg);
  return false;
}

static bool native_trampoline(JSContext *cx, unsigned argc, JS::Value *vp) {
  JS::CallArgs args = JS::CallArgsFromVp(argc, vp);
  void *data = js::GetFunctionNativeReserved(&args.callee(), 0).toPrivate();
  uint32_t top = LOCALS->length();
  H this_h = push(args.thisv());
  H argv = LOCALS->length();
  for (unsigned i = 0; i < argc; i++) push(args[i]);
  H ret = 0;
  bool ok = smc_rs_call(data, this_h, argv, argc, &ret);
  if (ok) {
    args.rval().set(ret ? val(ret) : JS::UndefinedValue());
  } else if (!JS_IsExceptionPending(cx)) {
    JS_ReportErrorUTF8(cx, "native function failed");
  }
  LOCALS->get().shrinkTo(top);
  return ok;
}

static void rejection_tracker(JSContext *cx, bool, JS::HandleObject promise,
                              JS::PromiseRejectionHandlingState state, void *) {
  uint32_t top = LOCALS->length();
  smc_rs_promise_rejection(push(JS::ObjectValue(*promise)),
                           state == JS::PromiseRejectionHandlingState::Handled);
  LOCALS->get().shrinkTo(top);
}

static bool module_load_hook(JSContext *cx, JS::HandleScript referrer, JS::HandleObject request,
                             JS::HandleValue, JS::HandleValue payload, uint32_t,
                             JS::ColumnNumberOneOrigin) {
  JS::RootedString specifier(cx, JS::GetModuleRequestSpecifier(cx, request));
  if (!specifier) return false;
  auto *pending = new PendingImport(cx);
  pending->referrer = referrer;
  pending->request = request;
  pending->payload = payload;
  IMPORTS.push_back(pending);
  bool dynamic = false;
  if (payload.isObject()) {
    JS::RootedObject p(cx, &payload.toObject());
    dynamic = JS::IsPromiseObject(p);
  }
  uint32_t top = LOCALS->length();
  JS::Value priv = referrer ? JS::GetScriptPrivate(referrer) : JS::UndefinedValue();
  H priv_h = priv.isUndefined() ? 0 : push(priv);
  smc_rs_module_request(IMPORTS.size() - 1, priv_h, push(JS::StringValue(specifier)), dynamic);
  LOCALS->get().shrinkTo(top);
  return true;
}

static bool module_metadata_hook(JSContext *cx, JS::HandleValue priv, JS::HandleObject meta) {
  return priv.isString() ? JS_DefineProperty(cx, meta, "url", priv, JSPROP_ENUMERATE) : true;
}

// The engine stamps encoded stencils with this and refuses to decode one
// with another, so a cache from a different engine build compiles afresh.
#ifndef SMC_ENGINE_ID
#define SMC_ENGINE_ID "unknown"
#endif
static bool engine_build_id(JS::BuildIdCharVector *id) {
  static const char ENGINE[] = SMC_ENGINE_ID;
  return id->append(ENGINE, sizeof(ENGINE) - 1);
}

// Scripts and modules compiled for the script cache, by the slot the caller
// gave: their stencils collect the functions compiled while they run, for
// smc_cache_encode.
struct CacheEntry {
  JS::PersistentRootedScript *script = nullptr;
  JS::PersistentRootedObject *module = nullptr;
};
static std::vector<CacheEntry> CACHE_ENTRIES;
static JS::TranscodeBuffer CACHE_OUT;

// A stencil decoded from `cached`, if it is a good one, or compiled.
static already_AddRefed<JS::Stencil> stencil_for(const JS::CompileOptions &opts,
                                                 JS::SourceText<mozilla::Utf8Unit> &source,
                                                 const uint8_t *cached, size_t cached_len, bool module) {
  if (cached_len) {
    JS::DecodeOptions decode(opts);
    JS::Stencil *stencil = nullptr;
    if (JS::DecodeStencil(CX, decode, JS::TranscodeRange(cached, cached_len), &stencil) ==
        JS::TranscodeResult::Ok)
      return already_AddRefed<JS::Stencil>(stencil);
    JS_ClearPendingException(CX);
  }
  return module ? JS::CompileModuleScriptToStencil(CX, opts, source)
                : JS::CompileGlobalScriptToStencil(CX, opts, source);
}
static void cache_track(int32_t slot, JS::Stencil *stencil, JS::HandleScript script, JS::HandleObject module) {
  if (slot < 0 || !JS::IsStencilCacheable(stencil)) return;
  bool started = false;
  bool ok = script ? JS::StartCollectingDelazifications(CX, script, stencil, started)
                   : JS::StartCollectingDelazifications(CX, module, stencil, started);
  if (!ok) return JS_ClearPendingException(CX);
  if (CACHE_ENTRIES.size() <= size_t(slot)) CACHE_ENTRIES.resize(slot + 1);
  CacheEntry &entry = CACHE_ENTRIES[slot];
  if (script) entry.script = new JS::PersistentRootedScript(CX, script);
  else entry.module = new JS::PersistentRootedObject(CX, module);
}

extern "C" {

bool smc_init(uint32_t heap_mb) {
  if (CX) return true;
  JS::SetProcessBuildIdOp(engine_build_id);
  if (!JS_Init()) return false;
  CX = JS_NewContext(size_t(heap_mb) * 1024 * 1024);
  if (!CX) return false;
  if (!js::UseInternalJobQueues(CX) || !JS::InitSelfHostedCode(CX)) return false;
  // Said once, at the first failure: a page usually catches the exception
  // it gets and carries on half drawn, so nothing else would say why.
  JS::SetOutOfMemoryCallback(CX, [](JSContext *, void *) {
    static bool said = false;
    if (!said) {
      said = true;
      fputs("obscura: the JavaScript engine ran out of memory; the page may be incomplete. "
            "Give the command more memory.\n", stderr);
    }
  }, nullptr);
  JS_SetGlobalJitCompilerOption(CX, JSJitCompilerOption::JSJITCOMPILER_PORTABLE_BASELINE_ENABLE, 1);
  JS_SetGlobalJitCompilerOption(CX, JSJitCompilerOption::JSJITCOMPILER_PORTABLE_BASELINE_WARMUP_THRESHOLD, 0);
  // The default quota is sized for a thread's default stack; ours is the
  // linker's stack-size, so tell the engine how deep it may recurse.
  JS_SetNativeStackQuota(CX, 6 * 1024 * 1024);
  LOCALS = new JS::PersistentRooted<ValueVec>(CX, ValueVec());
  GLOBALS = new JS::PersistentRooted<ValueVec>(CX, ValueVec());
  FIRST_GLOBAL = new JS::PersistentRootedObject(CX);
  push(JS::UndefinedValue());
  if (!GLOBALS->append(JS::UndefinedValue())) abort();
  JSRuntime *rt = JS_GetRuntime(CX);
  JS::SetModuleLoadHook(rt, module_load_hook);
  JS::SetModuleMetadataHook(rt, module_metadata_hook);
  JS::SetPromiseRejectionTrackerCallback(CX, rejection_tracker, nullptr);
  return true;
}

void smc_free(void *p) { free(p); }

// --- handle scopes and persistent handles ---
uint32_t smc_top() { return LOCALS->length(); }
void smc_truncate(uint32_t top) {
  if (top < LOCALS->length()) LOCALS->get().shrinkTo(top);
}
H smc_dup(H h) { return push(val(h)); }
uint32_t smc_global_new(H h) {
  if (!FREE_GLOBALS.empty()) {
    uint32_t g = FREE_GLOBALS.back();
    FREE_GLOBALS.pop_back();
    (*GLOBALS)[g].set(val(h));
    return g;
  }
  if (!GLOBALS->append(val(h))) abort();
  return GLOBALS->length() - 1;
}
H smc_global_get(uint32_t g) { return push((*GLOBALS)[g]); }
void smc_global_drop(uint32_t g) {
  (*GLOBALS)[g].setUndefined();
  FREE_GLOBALS.push_back(g);
}
bool smc_global_same(uint32_t a, uint32_t b) {
  return (*GLOBALS)[a].get().asRawBits() == (*GLOBALS)[b].get().asRawBits();
}
bool smc_global_is(uint32_t g, H h) { return (*GLOBALS)[g].get().asRawBits() == val(h).asRawBits(); }

// --- realms ---
H smc_new_context() {
  JS::RealmOptions options;
  // One compartment for every realm, so frames reach each other's objects
  // directly, as same-agent V8 contexts do.
  if (*FIRST_GLOBAL) options.creationOptions().setExistingCompartment(*FIRST_GLOBAL);
  JS::RootedObject global(
      CX, JS_NewGlobalObject(CX, &global_class, nullptr, JS::FireOnNewGlobalHook, options));
  if (!global) return 0;
  if (!*FIRST_GLOBAL) *FIRST_GLOBAL = global;
  JSAutoRealm ar(CX, global);
  if (!JS::InitRealmStandardClasses(CX)) return 0;
  return push(JS::ObjectValue(*global));
}
void *smc_enter(H global) { return JS::EnterRealm(CX, obj(global)); }
void smc_leave(void *old) { JS::LeaveRealm(CX, static_cast<JS::Realm *>(old)); }
H smc_current_global() {
  JSObject *g = JS::CurrentGlobalOrNull(CX);
  return g ? push(JS::ObjectValue(*g)) : 0;
}
// The global of the script that called the running native function: "whose
// code is running", where smc_current_global is the function's own realm.
H smc_caller_global() {
  JSObject *g = JS::GetScriptedCallerGlobal(CX);
  if (!g) g = JS::CurrentGlobalOrNull(CX);
  return g ? push(JS::ObjectValue(*g)) : 0;
}
// Per-context data, in the global object's application slots.
void smc_slot_set(H global, uint32_t slot, H value) {
  if (slot < JSCLASS_GLOBAL_APPLICATION_SLOTS) JS_SetReservedSlot(obj(global), slot, val(value));
}
H smc_slot_get(H global, uint32_t slot) {
  if (slot >= JSCLASS_GLOBAL_APPLICATION_SLOTS) return 0;
  JS::Value v = JS::GetReservedSlot(obj(global), slot);
  return v.isUndefined() ? 0 : push(v);
}
H smc_global_of(H object) {
  JSObject *o = obj(object);
  return o ? push(JS::ObjectValue(*JS::GetNonCCWObjectGlobal(o))) : 0;
}

// --- constructing values ---
H smc_undefined() { return push(JS::UndefinedValue()); }
H smc_null() { return push(JS::NullValue()); }
H smc_bool(bool b) { return push(JS::BooleanValue(b)); }
H smc_number(double d) { return push(JS::NumberValue(d)); }
H smc_string(const char *utf8, size_t len) {
  JSString *s = JS_NewStringCopyUTF8N(CX, JS::UTF8Chars(utf8, len));
  return s ? push(JS::StringValue(s)) : 0;
}
H smc_object() {
  JSObject *o = JS_NewPlainObject(CX);
  return o ? push(JS::ObjectValue(*o)) : 0;
}
H smc_array(uint32_t len) {
  JSObject *o = JS::NewArrayObject(CX, len);
  return o ? push(JS::ObjectValue(*o)) : 0;
}
static H smc_arraybuffer(const uint8_t *data, size_t len) {
  JS::RootedObject buffer(CX, JS::NewArrayBuffer(CX, len));
  if (!buffer) return 0;
  if (len) {
    bool shared;
    JS::AutoCheckCannotGC nogc;
    memcpy(JS::GetArrayBufferData(buffer, &shared, nogc), data, len);
  }
  return push(JS::ObjectValue(*buffer));
}
H smc_uint8array(const uint8_t *data, size_t len) {
  H buffer_h = smc_arraybuffer(data, len);
  if (!buffer_h) return 0;
  JS::RootedObject buffer(CX, obj(buffer_h));
  JSObject *view = JS_NewUint8ArrayWithBuffer(CX, buffer, 0, int64_t(len));
  return view ? push(JS::ObjectValue(*view)) : 0;
}
H smc_function(const char *name, uint32_t nargs, void *data) {
  JSFunction *f = js::NewFunctionWithReserved(CX, native_trampoline, nargs, 0, name);
  if (!f) return 0;
  JSObject *fo = JS_GetFunctionObject(f);
  js::SetFunctionNativeReserved(fo, 0, JS::PrivateValue(data));
  return push(JS::ObjectValue(*fo));
}
// The WeakMap for `name`, standing in for a v8::Private key: values are kept
// against objects where no script can see, enumerate or forge them, and
// frozen objects can carry them.
H smc_private(const char *name, size_t len) {
  std::string key(name, len);
  for (auto &entry : PRIVATES)
    if (entry.first == key) return push(JS::ObjectValue(**entry.second));
  JSObject *map = JS::NewWeakMapObject(CX);
  if (!map) return 0;
  PRIVATES.emplace_back(key, new JS::PersistentRootedObject(CX, map));
  return push(JS::ObjectValue(*map));
}
// The value kept for `object`; undefined when there is none.
H smc_private_get(H map, H object) {
  JS::RootedObject m(CX, obj(map));
  JS::RootedValue key(CX, val(object)), out(CX);
  if (!key.isObject()) return push(JS::UndefinedValue());
  return JS::GetWeakMapEntry(CX, m, key, &out) ? push(out) : 0;
}
bool smc_private_set(H map, H object, H value) {
  JS::RootedObject m(CX, obj(map));
  JS::RootedValue key(CX, val(object)), v(CX, val(value));
  if (!key.isObject()) return type_error("private value on a non-object");
  return JS::SetWeakMapEntry(CX, m, key, v);
}

// --- inspecting values ---
// 0 undefined, 1 null, 2 boolean, 3 number, 4 string, 5 symbol, 6 object, 7 function, 8 bigint
uint32_t smc_kind(H h) {
  JS::Value v = val(h);
  if (v.isUndefined()) return 0;
  if (v.isNull()) return 1;
  if (v.isBoolean()) return 2;
  if (v.isNumber()) return 3;
  if (v.isString()) return 4;
  if (v.isSymbol()) return 5;
  if (v.isObject()) return JS::IsCallable(&v.toObject()) ? 7 : 6;
  return 8;
}
bool smc_is_array(H h) {
  bool is = false;
  JS::RootedValue v(CX, val(h));
  return JS::IsArrayObject(CX, v, &is) && is;
}
bool smc_is_promise(H h) {
  JS::RootedObject o(CX, obj(h));
  return o && JS::IsPromiseObject(o);
}
bool smc_define(H object, H key, H value) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return type_error("property definition on a non-object");
  JS::RootedValue k(CX, val(key)), v(CX, val(value));
  JS::RootedId id(CX);
  return JS_ValueToId(CX, k, &id) && JS_DefinePropertyById(CX, o, id, v, JSPROP_ENUMERATE);
}
// Which builtin an object is: 1 Date, 2 RegExp, 3 Map, 4 Set, 5 Promise,
// 6 Error, 7 a boxed primitive, 8 an ArrayBuffer (shared or not), 9 a view,
// 10 a Proxy; 0 for anything else.
uint32_t smc_class(H h) {
  JS::RootedObject o(CX, obj(h));
  if (!o) return 0;
  if (js::IsProxy(o)) return 10;
  if (JS_IsArrayBufferViewObject(o)) return 9;
  if (JS::IsArrayBufferObject(o) || JS::IsSharedArrayBufferObject(o)) return 8;
  js::ESClass cls;
  if (!JS::GetBuiltinClass(CX, o, &cls)) {
    JS_ClearPendingException(CX);
    return 0;
  }
  switch (cls) {
    case js::ESClass::Date: return 1;
    case js::ESClass::RegExp: return 2;
    case js::ESClass::Map: return 3;
    case js::ESClass::Set: return 4;
    case js::ESClass::Promise: return 5;
    case js::ESClass::Error: return 6;
    case js::ESClass::Number:
    case js::ESClass::String:
    case js::ESClass::Boolean:
    case js::ESClass::BigInt: return 7;
    default: return 0;
  }
}
// The structured clone of a value, as malloc'd bytes.
bool smc_serialize(H h, uint8_t **out, size_t *len) {
  JS::RootedValue v(CX, val(h));
  JSStructuredCloneData data(JS::StructuredCloneScope::DifferentProcess);
  if (!JS_WriteStructuredClone(CX, v, &data, JS::StructuredCloneScope::DifferentProcess,
                               JS::CloneDataPolicy(), nullptr, nullptr, JS::UndefinedHandleValue))
    return false;
  *len = data.Size();
  *out = static_cast<uint8_t *>(malloc(*len ? *len : 1));
  size_t at = 0;
  data.ForEachDataChunk([&](const char *chunk, size_t size) {
    memcpy(*out + at, chunk, size);
    at += size;
    return true;
  });
  return true;
}
H smc_deserialize(const uint8_t *bytes, size_t len) {
  JSStructuredCloneData data(JS::StructuredCloneScope::DifferentProcess);
  if (!data.AppendBytes(reinterpret_cast<const char *>(bytes), len)) return type_error("out of memory"), 0;
  JS::RootedValue out(CX);
  if (!JS_ReadStructuredClone(CX, data, JS_STRUCTURED_CLONE_VERSION, JS::StructuredCloneScope::DifferentProcess,
                              &out, JS::CloneDataPolicy(), nullptr, nullptr))
    return 0;
  return push(out);
}
bool smc_same(H a, H b) { return val(a).asRawBits() == val(b).asRawBits(); }
bool smc_strict_equals(H a, H b) {
  bool eq = false;
  JS::RootedValue x(CX, val(a)), y(CX, val(b));
  return JS::StrictlyEqual(CX, x, y, &eq) && eq;
}
bool smc_to_bool(H h) { return JS::ToBoolean(JS::RootedValue(CX, val(h))); }
bool smc_to_number(H h, double *out) {
  JS::RootedValue v(CX, val(h));
  return JS::ToNumber(CX, v, out);
}
// ToString(h) as malloc'd UTF-8.
bool smc_to_utf8(H h, char **out, size_t *len) {
  JS::RootedValue v(CX, val(h));
  JS::RootedString s(CX, v.isString() ? v.toString() : JS::ToString(CX, v));
  if (!s) return false;
  JS::UniqueChars chars = JS_EncodeStringToUTF8(CX, s);
  if (!chars) return false;
  *len = strlen(chars.get());
  // Strings holding NULs are rare here; take the exact length when they do.
  size_t exact = JS::GetDeflatedUTF8StringLength(JS::StringToLinearString(CX, s));
  if (exact != *len) {
    *out = static_cast<char *>(malloc(exact + 1));
    JSLinearString *linear = JS::StringToLinearString(CX, s);
    *len = JS::DeflateStringToUTF8Buffer(linear, mozilla::Span(*out, exact));
    return true;
  }
  *out = static_cast<char *>(malloc(*len + 1));
  memcpy(*out, chars.get(), *len + 1);
  return true;
}
// The bytes of an ArrayBuffer or a view. The pointer is only valid until the
// next call into the engine.
bool smc_buffer(H h, uint8_t **data, size_t *len) {
  JSObject *o = obj(h);
  if (!o) return false;
  bool shared;
  if (JS_IsArrayBufferViewObject(o)) {
    js::GetArrayBufferViewLengthAndData(o, len, &shared, data);
    return true;
  }
  if (JS::IsArrayBufferObject(o)) {
    JS::GetArrayBufferLengthAndData(o, len, &shared, data);
    return true;
  }
  return false;
}
bool smc_array_length(H h, uint32_t *len) {
  JS::RootedObject o(CX, obj(h));
  return o && JS::GetArrayLength(CX, o, len);
}

// --- properties and calls ---
H smc_get(H object, H key) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return type_error("property read on a non-object"), 0;
  JS::RootedValue k(CX, val(key)), out(CX);
  JS::RootedId id(CX);
  if (!JS_ValueToId(CX, k, &id) || !JS_GetPropertyById(CX, o, id, &out)) return 0;
  return push(out);
}
bool smc_set(H object, H key, H value) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return type_error("property write on a non-object");
  JS::RootedValue k(CX, val(key)), v(CX, val(value));
  JS::RootedId id(CX);
  return JS_ValueToId(CX, k, &id) && JS_SetPropertyById(CX, o, id, v);
}
// 0 no, 1 yes, 2 exception
uint32_t smc_has(H object, H key) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return 0;
  JS::RootedValue k(CX, val(key));
  JS::RootedId id(CX);
  bool found = false;
  if (!JS_ValueToId(CX, k, &id) || !JS_HasPropertyById(CX, o, id, &found)) return 2;
  return found;
}
bool smc_delete(H object, H key) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return false;
  JS::RootedValue k(CX, val(key));
  JS::RootedId id(CX);
  JS::ObjectOpResult result;
  return JS_ValueToId(CX, k, &id) && JS_DeletePropertyById(CX, o, id, result);
}
H smc_get_index(H object, uint32_t index) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return 0;
  JS::RootedValue out(CX);
  return JS_GetElement(CX, o, index, &out) ? push(out) : 0;
}
bool smc_set_index(H object, uint32_t index, H value) {
  JS::RootedObject o(CX, obj(object));
  JS::RootedValue v(CX, val(value));
  return o && JS_SetElement(CX, o, index, v);
}
// The object's own enumerable string keys, as an array.
H smc_own_keys(H object) {
  JS::RootedObject o(CX, obj(object));
  if (!o) return 0;
  JS::Rooted<JS::IdVector> ids(CX, JS::IdVector(CX));
  if (!JS_Enumerate(CX, o, &ids)) return 0;
  JS::RootedObject out(CX, JS::NewArrayObject(CX, ids.length()));
  if (!out) return 0;
  for (size_t i = 0; i < ids.length(); i++) {
    JS::RootedValue key(CX);
    if (!JS_IdToValue(CX, ids[i], &key) || !JS_SetElement(CX, out, i, key)) return 0;
  }
  return push(JS::ObjectValue(*out));
}
H smc_call(H function, H receiver, const H *argv, uint32_t argc) {
  JS::RootedValue f(CX, val(function)), self(CX, val(receiver)), out(CX);
  JS::RootedValueVector args(CX);
  for (uint32_t i = 0; i < argc; i++)
    if (!args.append(val(argv[i]))) return 0;
  return JS::Call(CX, self, f, args, &out) ? push(out) : 0;
}

// --- exceptions ---
bool smc_exception_pending() { return JS_IsExceptionPending(CX); }
H smc_exception_take() {
  JS::RootedValue e(CX);
  if (!JS_GetPendingException(CX, &e)) return 0;
  JS_ClearPendingException(CX);
  return push(e);
}
void smc_exception_clear() { JS_ClearPendingException(CX); }
void smc_throw(H h) {
  JS::RootedValue e(CX, val(h));
  JS_SetPendingException(CX, e);
}
// kind: 0 Error, 1 TypeError, 2 RangeError
H smc_new_error(uint32_t kind, H message) {
  JS::RootedString msg(CX, val(message).toString());
  // The file name must be a string: the engine stores it as one, unchecked,
  // and a null one is a garbage string the collector later faults marking.
  JS::RootedString file(CX, JS_GetEmptyString(CX));
  JS::RootedValue out(CX);
  JSExnType type = kind == 1 ? JSEXN_TYPEERR : kind == 2 ? JSEXN_RANGEERR : JSEXN_ERR;
  if (!JS::CreateError(CX, type, nullptr, file, 0, JS::ColumnNumberOneOrigin(1), nullptr, msg,
                       JS::NothingHandleValue, &out))
    return 0;
  return push(out);
}

// --- scripts ---
// `cached` is an encoded stencil of this source, or empty; `slot` is where
// smc_cache_encode finds the script, or -1 not to cache it.
H smc_compile(const char *src, size_t len, const char *url, uint32_t line, const uint8_t *cached,
              size_t cached_len, int32_t slot) {
  JS::CompileOptions opts(CX);
  opts.setFileAndLine(url, line ? line : 1);
  JS::SourceText<mozilla::Utf8Unit> source;
  if (!source.init(CX, src, len, JS::SourceOwnership::Borrowed)) return 0;
  JS::RootedScript script(CX);
  if (cached_len || slot >= 0) {
    RefPtr<JS::Stencil> stencil = stencil_for(opts, source, cached, cached_len, false);
    if (!stencil) return 0;
    JS::InstantiateOptions instantiate(opts);
    script = JS::InstantiateGlobalStencil(CX, instantiate, stencil);
    if (!script) return 0;
    cache_track(slot, stencil, script, nullptr);
  } else {
    // Not cached: the engine's own path, which a stencil round trip slows.
    script = JS::Compile(CX, opts, source);
    if (!script) return 0;
  }
  // The URL, as the referrer of any import() the script makes.
  JSString *u = JS_NewStringCopyZ(CX, url);
  if (!u) return 0;
  JS::SetScriptPrivate(script, JS::StringValue(u));
  // A script isn't a Value, so its handle is the number of its SCRIPTS slot.
  SCRIPTS.push_back(new JS::PersistentRootedScript(CX, script));
  return push(JS::Int32Value(SCRIPTS.size() - 1));
}
// Runs a compiled script, once: the slot is released.
H smc_run(H script_h) {
  JS::PersistentRootedScript *slot = SCRIPTS[val(script_h).toInt32()];
  if (!slot) return type_error("script already run"), 0;
  JS::RootedScript script(CX, *slot);
  delete slot;
  SCRIPTS[val(script_h).toInt32()] = nullptr;
  JS::RootedValue out(CX);
  return JS_ExecuteScript(CX, script, &out) ? push(out) : 0;
}

// --- modules ---
H smc_compile_module(const char *src, size_t len, const char *url, const uint8_t *cached,
                     size_t cached_len, int32_t slot) {
  JS::CompileOptions opts(CX);
  opts.setFileAndLine(url, 1);
  JS::SourceText<mozilla::Utf8Unit> source;
  if (!source.init(CX, src, len, JS::SourceOwnership::Borrowed)) return 0;
  JS::RootedObject module(CX);
  if (cached_len || slot >= 0) {
    RefPtr<JS::Stencil> stencil = stencil_for(opts, source, cached, cached_len, true);
    if (!stencil) return 0;
    JS::InstantiateOptions instantiate(opts);
    module = JS::InstantiateModuleStencil(CX, instantiate, stencil);
    if (!module) return 0;
    cache_track(slot, stencil, nullptr, module);
  } else {
    module = JS::CompileModule(CX, opts, source);
    if (!module) return 0;
  }
  JSString *u = JS_NewStringCopyZ(CX, url);
  if (!u) return 0;
  JS::SetModulePrivate(module, JS::StringValue(u));
  return push(JS::ObjectValue(*module));
}
// The stencil of the script or module in `slot`, with the functions compiled
// while it ran, encoded; false if there is none or it can't be encoded. The
// bytes stay valid until the next call. Collecting stops: call it once.
bool smc_cache_encode(uint32_t slot, const uint8_t **out, size_t *out_len) {
  if (slot >= CACHE_ENTRIES.size()) return false;
  CacheEntry entry = std::exchange(CACHE_ENTRIES[slot], CacheEntry{});
  JS::Stencil *raw = nullptr;
  bool ok = false;
  if (entry.script) {
    JS::RootedScript script(CX, *entry.script);
    JSAutoRealm realm(CX, script);
    ok = JS::FinishCollectingDelazifications(CX, script, &raw);
    delete entry.script;
  } else if (entry.module) {
    JS::RootedObject module(CX, *entry.module);
    JSAutoRealm realm(CX, module);
    ok = JS::FinishCollectingDelazifications(CX, module, &raw);
    delete entry.module;
  }
  RefPtr<JS::Stencil> stencil = already_AddRefed<JS::Stencil>(raw);
  CACHE_OUT.clear();
  if (!ok || !stencil || JS::EncodeStencil(CX, stencil, CACHE_OUT) != JS::TranscodeResult::Ok) {
    JS_ClearPendingException(CX);
    return false;
  }
  *out = CACHE_OUT.begin();
  *out_len = CACHE_OUT.length();
  return true;
}

// Starts loading the module's imports; the returned promise settles once
// every request the load hook reported has been finished or failed.
H smc_module_load(H module_h) {
  JS::RootedObject module(CX, obj(module_h)), promise(CX);
  JS::RootedValue host(CX);
  if (!JS::LoadRequestedModules(CX, module, host, &promise)) return 0;
  return push(JS::ObjectValue(*promise));
}
// Answers an import request, once: its record is released.
bool smc_module_finish(uint32_t pending, H module_h) {
  PendingImport *p = IMPORTS[pending];
  if (!p) return true;
  IMPORTS[pending] = nullptr;
  JS::RootedObject module(CX, obj(module_h));
  bool dynamic = false;
  if (p->payload.isObject()) {
    JS::RootedObject payload(CX, &p->payload.toObject());
    dynamic = JS::IsPromiseObject(payload);
  }
  bool ok = JS::FinishLoadingImportedModule(CX, p->referrer, p->request, p->payload, module, dynamic);
  delete p;
  return ok;
}
bool smc_module_fail(uint32_t pending, H error) {
  PendingImport *p = IMPORTS[pending];
  if (!p) return true;
  IMPORTS[pending] = nullptr;
  JS::RootedValue e(CX, val(error));
  bool ok = JS::FinishLoadingImportedModuleFailed(CX, p->payload, e);
  delete p;
  return ok;
}
bool smc_module_link(H module_h) {
  JS::RootedObject module(CX, obj(module_h));
  return JS::ModuleLink(CX, module);
}
H smc_module_evaluate(H module_h) {
  JS::RootedObject module(CX, obj(module_h));
  JS::RootedValue out(CX);
  return JS::ModuleEvaluate(CX, module, &out) ? push(out) : 0;
}

H smc_module_namespace(H module_h) {
  JS::RootedObject module(CX, obj(module_h));
  JSObject *ns = JS::GetModuleNamespace(CX, module);
  return ns ? push(JS::ObjectValue(*ns)) : 0;
}

// --- promises and jobs ---
H smc_promise_new() {
  JSObject *p = JS::NewPromiseObject(CX, nullptr);
  return p ? push(JS::ObjectValue(*p)) : 0;
}
bool smc_promise_settle(H promise, H value, bool reject) {
  JS::RootedObject p(CX, obj(promise));
  JS::RootedValue v(CX, val(value));
  return reject ? JS::RejectPromise(CX, p, v) : JS::ResolvePromise(CX, p, v);
}
// 0 pending, 1 fulfilled, 2 rejected
uint32_t smc_promise_state(H promise) {
  JS::RootedObject p(CX, obj(promise));
  switch (JS::GetPromiseState(p)) {
    case JS::PromiseState::Fulfilled: return 1;
    case JS::PromiseState::Rejected: return 2;
    default: return 0;
  }
}
H smc_promise_result(H promise) {
  JS::RootedObject p(CX, obj(promise));
  return push(JS::GetPromiseResult(p));
}
void smc_run_jobs() { js::RunJobs(CX); }

// --- JSON ---
H smc_json_parse(const char *utf8, size_t len) {
  JS::RootedString s(CX, JS_NewStringCopyUTF8N(CX, JS::UTF8Chars(utf8, len)));
  JS::RootedValue out(CX);
  if (!s || !JS_ParseJSON(CX, s, &out)) return 0;
  return push(out);
}
static bool json_write(const char16_t *buf, uint32_t len, void *data) {
  auto *out = static_cast<std::u16string *>(data);
  out->append(buf, len);
  return true;
}
// *out is null when the value has no JSON form (undefined, a function).
bool smc_json_stringify(H h, char **out, size_t *len) {
  JS::RootedValue v(CX, val(h));
  std::u16string text;
  *out = nullptr;
  if (!JS_Stringify(CX, &v, nullptr, JS::NullHandleValue, json_write, &text)) return false;
  if (text.empty()) return true;
  JS::UniqueChars utf8(
      JS::CharsToNewUTF8CharsZ(CX, mozilla::Range<const char16_t>(text.data(), text.size())).c_str());
  if (!utf8) return false;
  *len = strlen(utf8.get());
  *out = static_cast<char *>(malloc(*len + 1));
  memcpy(*out, utf8.get(), *len + 1);
  return true;
}

// --- memory ---
void smc_gc() { JS_GC(CX); }
size_t smc_heap_bytes() { return JS_GetGCParameter(CX, JSGC_BYTES); }

}  // extern "C"
