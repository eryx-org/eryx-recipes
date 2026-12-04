//! A stand-in for deno_core that runs JavaScript on SpiderMonkey.
//!
//! obscura is written against deno_core and rusty_v8. V8 has no WebAssembly
//! port, so this crate takes deno_core's name and implements the part of both
//! APIs that obscura uses, on SpiderMonkey's interpreter (see shim.cpp).
//!
//! What differs from the real thing:
//! - one engine and one thread per process, so isolates carry no state and
//!   nothing can terminate a running script from outside it;
//! - a "snapshot" is the bootstrap script's source, evaluated in each new
//!   context;
//! - op arguments and results are copied across the boundary (buffers too),
//!   and `#[serde]` values go through JSON.

pub mod error;
mod ffi;
mod ops;
mod runtime;
mod script_cache;
pub mod serde_v8;
pub mod v8;

pub use deno_core_macros::op2;
pub use futures;
pub use ops::*;
pub use runtime::*;
pub use url::Url as ModuleSpecifier;

// SpiderMonkey's wasi build links encoding_rs's C API, and ICU4X's for
// Intl.Segmenter and calendars.
use encoding_c as _;
use encoding_c_mem as _;
use icu_capi as _;

/// Gecko installs its Rust panic hook here; this embedding has none.
#[no_mangle]
extern "C" fn install_rust_hooks() {}

/// Resolves an import specifier against its referrer, as a URL.
pub fn resolve_import(specifier: &str, base: &str) -> Result<ModuleSpecifier, url::ParseError> {
    match ModuleSpecifier::parse(specifier) {
        Ok(url) => Ok(url),
        Err(url::ParseError::RelativeUrlWithoutBase)
            if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") =>
        {
            ModuleSpecifier::parse(base)?.join(specifier)
        }
        Err(error) => Err(error),
    }
}
