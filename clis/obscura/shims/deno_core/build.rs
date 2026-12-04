//! Compiles shim.cpp against SpiderMonkey's headers and links the engine.
//!
//! The engine is a directory holding SpiderMonkey's `include/` and
//! `libspidermonkey.a`: `SPIDERMONKEY_DIR`, or `spidermonkey` at the
//! workspace root, where the recipe's patch script builds it.
//! `WASI_SDK_PATH` is the WASI SDK whose clang++ and libc++ build the shim.
//! With no engine there, nothing is compiled, which is enough for
//! `cargo check`.
use std::env;

fn main() {
    println!("cargo:rerun-if-changed=shim.cpp");
    println!("cargo:rerun-if-env-changed=SPIDERMONKEY_DIR");
    println!("cargo:rerun-if-env-changed=WASI_SDK_PATH");
    // This crate is vendor/deno_core in obscura's tree.
    let default = format!("{}/../../spidermonkey", env::var("CARGO_MANIFEST_DIR").unwrap());
    let sm = env::var("SPIDERMONKEY_DIR").unwrap_or(default);
    if !std::path::Path::new(&sm).join("libspidermonkey.a").exists() {
        return;
    }
    let sdk = env::var("WASI_SDK_PATH").expect("WASI_SDK_PATH");
    // The engine build, from the stamp the recipe's patch script writes, for
    // the script cache: an encoded stencil only decodes with the same one.
    println!("cargo:rerun-if-changed={sm}/.stamp");
    let engine = std::fs::read_to_string(format!("{sm}/.stamp")).unwrap_or_else(|_| "unstamped".into());
    let engine = engine.trim().replace(['"', '\\'], "");
    let target = env::var("TARGET").unwrap();
    cc::Build::new()
        .cpp(true)
        .compiler(format!("{sdk}/bin/clang++"))
        .archiver(format!("{sdk}/bin/llvm-ar"))
        .file("shim.cpp")
        .define("SMC_ENGINE_ID", Some(format!("\"{engine}\"").as_str()))
        .include(format!("{sm}/include"))
        // The engine's build configuration: object layouts depend on it.
        .flag(format!("-include{sm}/include/js-confdefs.h"))
        .flags(["-std=gnu++23", "-fno-rtti", "-fno-exceptions", "-fno-sized-deallocation", "-fno-aligned-new", "-w"])
        .cpp_link_stdlib(None)
        .compile("smcshim");
    println!("cargo:rustc-link-search=native={sm}");
    println!("cargo:rustc-link-lib=static=spidermonkey");
    // The SDK's C++ runtime (the engine is built without exceptions) and the
    // emulation libraries the engine needs, copied to a directory of their
    // own: the SDK's directory also has a libc.a, which must not be found
    // ahead of the one Rust links.
    let lib = format!("{sdk}/share/wasi-sysroot/lib/{target}");
    let out = env::var("OUT_DIR").unwrap();
    for (dir, name) in [
        ("noeh/", "c++"),
        ("noeh/", "c++abi"),
        ("", "wasi-emulated-signal"),
        ("", "wasi-emulated-process-clocks"),
        ("", "wasi-emulated-getpid"),
    ] {
        let file = format!("lib{name}.a");
        std::fs::copy(format!("{lib}/{dir}{file}"), format!("{out}/{file}")).unwrap_or_else(|e| panic!("{lib}/{dir}{file}: {e}"));
        println!("cargo:rustc-link-lib=static={name}");
    }
    println!("cargo:rustc-link-search=native={out}");
}
