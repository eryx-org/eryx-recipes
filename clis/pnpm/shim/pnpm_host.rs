//! In-guest replacement for pnpm's `pnpm_host` import module.
//!
//! Upstream's WebContainer build imports these seven functions from a
//! Node.js supervisor. Here they are ordinary Rust: operations run on a
//! small pool of (cooperative, wasip3) threads, and HTTP is ureq + rustls
//! over the sandbox's sockets. The protocol (JSON control message, optional
//! byte payload, result kept until read or cancelled) is unchanged, so
//! nothing above `pnpm-webcontainer-sys` needs patching.
//!
//! Only what `pnpm install` / `pnpm add` reach is implemented:
//! `network.request`, `stream.read`, `terminal.status`, `signal.next`.

use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io::{IsTerminal, Read},
    sync::{Arc, Condvar, LazyLock, Mutex, mpsc},
};

type Stream = Arc<Mutex<Box<dyn Read + Send>>>;
type Job = (u32, Value, Option<Vec<u8>>);

struct Done {
    json: Vec<u8>,
    binary: Option<Vec<u8>>,
    /// The stream a `network.request` result owns, closed if it's cancelled unread.
    handle: Option<u32>,
}

#[derive(Default)]
struct State {
    next: u32,
    /// Started operations: `None` while running, `Some` once settled.
    pending: HashMap<u32, Option<Done>>,
    completed: VecDeque<u32>,
    streams: HashMap<u32, Stream>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static COMPLETED: Condvar = Condvar::new();

// Every thread is a fiber in the host, which allows a store 64 (wasmtime's
// default) and fails the command, not the spawn, past that. pnpm's own
// threads take up to about 35 (see the tokio cap in patch-pnpm-wasip3.sh;
// `available_parallelism` is 1 here, so tokio has one worker and rayon its
// minimum of four), so this pool stays inside the rest.
// ponytail: fixed pool; a request waiting for its response's head, or a
// body read waiting for bytes, holds a worker, and the rest queue. That
// covers the patch's network concurrency of 8 with room for body reads.
const WORKERS: usize = 12;

static JOBS: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::channel::<Job>();
    let receiver = Arc::new(Mutex::new(receiver));
    for _ in 0..WORKERS {
        let receiver = Arc::clone(&receiver);
        std::thread::Builder::new()
            .name("eryx-pnpm-host".into())
            .stack_size(1 << 20)
            .spawn(move || {
                loop {
                    let job = receiver.lock().expect("job queue poisoned").recv();
                    let Ok((id, message, binary)) = job else { return };
                    settle(id, dispatch(&message, binary));
                }
            })
            .expect("failed to spawn host worker");
    }
    sender
});

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    // pnpm's shared redirect policy follows redirects itself, and treats
    // 4xx/5xx as responses, so ureq must do neither.
    // ponytail: no timeouts (timeoutMs/totalTimeoutMs are ignored); the
    // sandbox's own wall-clock limit is the backstop. Wire them through
    // ureq's per-request config if hung registries become a problem.
    //
    // eryx's child proxy needs nothing more: ureq takes the proxy from
    // `$HTTPS_PROXY`/`$HTTP_PROXY` by default, and the proxy's CA is in
    // `$SSL_CERT_FILE`. Without that variable the built-in webpki roots apply.
    let mut tls = ureq::tls::TlsConfig::builder();
    if let Some(pem) = std::env::var_os("SSL_CERT_FILE").and_then(|file| std::fs::read(file).ok()) {
        let certs: Vec<_> = ureq::tls::parse_pem(&pem)
            .filter_map(|item| match item {
                Ok(ureq::tls::PemItem::Certificate(cert)) => Some(cert),
                _ => None,
            })
            .collect();
        // A file with no certificates in it would trust nothing at all.
        if !certs.is_empty() {
            tls = tls.root_certs(ureq::tls::RootCerts::new_with_certs(&certs));
        }
    }
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(tls.build())
        .build()
        .into()
});

/// Set what upstream's supervisor passes in the environment, where the
/// caller hasn't: pnpm reads these `PNPM_WASM_*` variables instead of asking
/// the system, and stops without them. Called first thing in `main`, before
/// any other thread exists.
///
/// The platform is what a lockfile's optional dependencies are matched
/// against. Nothing native runs in the sandbox, so `linux`/`x64` is only the
/// commonest answer; `supportedArchitectures` in pnpm-workspace.yaml
/// overrides it.
pub fn set_default_environment() {
    // eryx-build's start-up object has already moved to `$PWD`.
    let cwd = std::env::current_dir().map_or_else(|_| "/".into(), std::path::PathBuf::into_os_string);
    let tmp = std::env::var_os("TMPDIR").unwrap_or_else(|| "/tmp".into());
    let defaults: [(&str, &std::ffi::OsStr); 7] = [
        ("PNPM_WASM_CWD", &cwd),
        ("PNPM_WASM_TMPDIR", &tmp),
        ("PNPM_WASM_PID", "1".as_ref()),
        ("PNPM_WASM_HOSTNAME", "localhost".as_ref()),
        ("PNPM_WASM_PLATFORM", "linux".as_ref()),
        ("PNPM_WASM_ARCH", "x64".as_ref()),
        ("PNPM_WASM_EXECUTABLE", "/usr/bin/pnpm".as_ref()),
    ];
    for (key, value) in defaults {
        if std::env::var_os(key).is_none() {
            // SAFETY: no other thread exists yet to read the environment.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().expect("host state poisoned")
}

fn dispatch(message: &Value, binary: Option<Vec<u8>>) -> Result<(Value, Option<Vec<u8>>), String> {
    let operation = message["operation"].as_str().unwrap_or_default();
    match operation {
        "network.request" => request(message, binary).map(|value| (value, None)),
        "stream.read" => read(message),
        "terminal.status" => Ok((
            json!({
                "stdin": std::io::stdin().is_terminal(),
                "stdout": std::io::stdout().is_terminal(),
                "stderr": std::io::stderr().is_terminal(),
            }),
            None,
        )),
        _ => Err(format!("{operation} is not supported in eryx")),
    }
}

fn request(message: &Value, body: Option<Vec<u8>>) -> Result<Value, String> {
    let url = message["url"].as_str().ok_or("Invalid HTTP request URL")?;
    let mut builder = ureq::http::Request::builder()
        .method(message["method"].as_str().unwrap_or("GET"))
        .uri(url);
    for header in message["headers"].as_array().into_iter().flatten() {
        if let (Some(name), Some(value)) = (header[0].as_str(), header[1].as_str()) {
            builder = builder.header(name, value);
        }
    }
    let response = match body {
        Some(body) => AGENT.run(builder.body(body).map_err(|error| error.to_string())?),
        None => AGENT.run(builder.body(()).map_err(|error| error.to_string())?),
    }
    .map_err(|error| error.to_string())?;

    // ureq decodes a gzip body and drops its `content-encoding` and
    // `content-length`, as the JS host's fetch does; any other encoding
    // reaches pnpm as the server sent it, headers included.
    let headers: Vec<_> = response
        .headers()
        .iter()
        .map(|(name, value)| json!([name.as_str(), String::from_utf8_lossy(value.as_bytes())]))
        .collect();
    let status = response.status().as_u16();
    let reader: Box<dyn Read + Send> = Box::new(response.into_body().into_reader());
    let mut state = state();
    state.next += 1;
    let handle = state.next;
    state.streams.insert(handle, Arc::new(Mutex::new(reader)));
    Ok(json!({ "handle": handle, "status": status, "headers": headers, "url": url }))
}

fn read(message: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let handle = message["handle"].as_u64().unwrap_or_default() as u32;
    let stream = state().streams.get(&handle).cloned().ok_or("Invalid stream handle")?;
    let mut bytes = vec![0; message["maxBytes"].as_u64().unwrap_or(65_536).clamp(1, 65_536) as usize];
    let count = stream
        .lock()
        .expect("stream poisoned")
        .read(&mut bytes)
        .map_err(|error| error.to_string())?;
    if count == 0 {
        return Ok((json!({ "done": true }), None));
    }
    bytes.truncate(count);
    Ok((json!({ "done": false }), Some(bytes)))
}

fn settle(id: u32, result: Result<(Value, Option<Vec<u8>>), String>) {
    let handle = result.as_ref().ok().and_then(|(value, _)| value["handle"].as_u64()).map(|handle| handle as u32);
    let (envelope, binary) = match result {
        Ok((value, binary)) => {
            (json!({ "ok": true, "value": value, "binaryLength": binary.as_ref().map(Vec::len) }), binary)
        }
        Err(message) => (json!({ "ok": false, "error": { "message": message } }), None),
    };
    let json = serde_json::to_vec(&envelope).expect("JSON values always serialize");
    let mut state = state();
    match state.pending.get_mut(&id) {
        Some(entry) => {
            *entry = Some(Done { json, binary, handle });
            state.completed.push_back(id);
            COMPLETED.notify_all();
        }
        // Cancelled while running: nobody will read the result.
        None => {
            if let Some(handle) = handle {
                state.streams.remove(&handle);
            }
        }
    }
}

/// Copies `source` to `pointer`, or answers `-2` if it doesn't fit.
unsafe fn copy_out(source: &[u8], pointer: *mut u8, length: usize) -> i32 {
    if source.len() > length {
        return -2;
    }
    // SAFETY: the caller passes a live buffer of `length` bytes, and
    // `source` (owned by the host state) cannot overlap guest-owned memory.
    unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), pointer, source.len()) };
    source.len() as i32
}

pub unsafe fn operation_start(
    pointer: *const u8,
    length: usize,
    binary_pointer: *const u8,
    binary_length: usize,
) -> i32 {
    // SAFETY: the caller passes a live slice of `length` bytes.
    let Ok(message) = serde_json::from_slice::<Value>(unsafe { std::slice::from_raw_parts(pointer, length) })
    else {
        return -2;
    };
    // SAFETY: a non-null payload is a live slice of `binary_length` bytes.
    let binary = (!binary_pointer.is_null() && binary_length > 0)
        .then(|| unsafe { std::slice::from_raw_parts(binary_pointer, binary_length) }.to_vec());
    let id = {
        let mut state = state();
        state.next += 1;
        let id = state.next;
        state.pending.insert(id, None);
        id
    };
    // No signals reach the sandbox: this stays pending for good.
    if message["operation"] != "signal.next" && JOBS.send((id, message, binary)).is_err() {
        return -2;
    }
    id as i32
}

pub unsafe fn response_len(identifier: u32) -> i32 {
    match state().pending.get(&identifier) {
        Some(Some(done)) => done.json.len() as i32,
        Some(None) => -1,
        None => -2,
    }
}

pub unsafe fn response_read(identifier: u32, pointer: *mut u8, length: usize) -> i32 {
    let mut state = state();
    let Some(Some(done)) = state.pending.get(&identifier) else { return -2 };
    // SAFETY: forwarded from the caller.
    let copied = unsafe { copy_out(&done.json, pointer, length) };
    if copied >= 0 && done.binary.is_none() {
        state.pending.remove(&identifier);
    }
    copied
}

pub unsafe fn response_binary_read(identifier: u32, pointer: *mut u8, length: usize) -> i32 {
    let mut state = state();
    let Some(Some(Done { binary: Some(binary), .. })) = state.pending.get(&identifier) else { return -2 };
    // SAFETY: forwarded from the caller.
    let copied = unsafe { copy_out(binary, pointer, length) };
    if copied >= 0 {
        state.pending.remove(&identifier);
    }
    copied
}

pub unsafe fn operation_cancel(identifier: u32) {
    let mut state = state();
    if let Some(Some(Done { handle: Some(handle), .. })) = state.pending.remove(&identifier) {
        state.streams.remove(&handle);
    }
}

pub unsafe fn wait_completion() -> i32 {
    let mut state = state();
    loop {
        while let Some(id) = state.completed.pop_front() {
            if state.pending.contains_key(&id) {
                return id as i32;
            }
        }
        state = COMPLETED.wait(state).expect("host state poisoned");
    }
}

pub unsafe fn resource_close(handle: u32) -> i32 {
    state().streams.remove(&handle);
    0
}
