//! JavaScript exceptions as Rust values.

use crate::ffi::{self, *};
use crate::v8;

pub type ModuleLoaderError = deno_error::JsErrorBox;
/// What the runtime's fallible entry points return.
pub type CoreError = Box<JsError>;

#[derive(Debug, Clone, Default)]
pub struct JsStackFrame {
    pub function_name: Option<String>,
    pub file_name: Option<String>,
    pub line_number: Option<i64>,
    pub column_number: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct JsError {
    pub name: Option<String>,
    pub message: Option<String>,
    pub stack: Option<String>,
    /// `Uncaught <name>: <message>`, as V8 words it.
    pub exception_message: String,
    pub frames: Vec<JsStackFrame>,
}

impl std::fmt::Display for JsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.stack.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.exception_message))
    }
}
impl std::error::Error for JsError {}

fn property(object: H, name: &str) -> Option<String> {
    // SAFETY: the handles are live; a getter that throws is ignored.
    unsafe {
        if smc_kind(object) < 6 {
            return None;
        }
        let value = smc_get(object, ffi::string(name));
        if value == 0 {
            smc_exception_clear();
            return None;
        }
        (smc_kind(value) == 4 || smc_kind(value) == 3).then(|| ffi::to_string(value)).flatten()
    }
}

impl JsError {
    pub fn from_v8_exception<S>(_scope: &mut S, exception: v8::Local<'_, v8::Value>) -> Box<JsError> {
        Box::new(Self::from_handle(exception.handle()))
    }

    pub(crate) fn from_handle(exception: H) -> JsError {
        // SAFETY: reading the exception must not disturb a pending one.
        let pending = unsafe { if smc_exception_pending() { smc_exception_take() } else { 0 } };
        let name = property(exception, "name");
        let message = property(exception, "message");
        let text = ffi::to_string(exception).unwrap_or_else(|| {
            // SAFETY: a toString that throws leaves an exception to drop.
            unsafe { smc_exception_clear() };
            "exception".to_string()
        });
        // SpiderMonkey's stack: one `function@file:line:column` per line.
        let raw_stack = property(exception, "stack").unwrap_or_default();
        let frames: Vec<JsStackFrame> = raw_stack
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                let (function, location) = line.split_once('@').unwrap_or(("", line));
                let mut parts = location.rsplitn(3, ':');
                let column = parts.next().and_then(|c| c.parse().ok());
                let line_number = parts.next().and_then(|l| l.parse().ok());
                let file = parts.next().map(str::to_string);
                JsStackFrame {
                    function_name: (!function.is_empty()).then(|| function.to_string()),
                    file_name: file,
                    line_number,
                    column_number: column,
                }
            })
            .collect();
        // V8's `stack` starts with the message and indents its frames.
        let stack = (!frames.is_empty()).then(|| {
            let mut out = text.clone();
            for frame in &frames {
                out.push_str(&format!(
                    "\n    at {} ({}:{}:{})",
                    frame.function_name.as_deref().unwrap_or("<anonymous>"),
                    frame.file_name.as_deref().unwrap_or(""),
                    frame.line_number.unwrap_or(0),
                    frame.column_number.unwrap_or(0),
                ));
            }
            out
        });
        if pending != 0 {
            // SAFETY: the handle is live.
            unsafe { smc_throw(pending) };
        }
        JsError { name, message, stack, exception_message: format!("Uncaught {text}"), frames }
    }

    /// The pending exception, taken off the context.
    pub(crate) fn take_pending() -> Box<JsError> {
        // SAFETY: takes the pending exception, if there is one.
        let exception = unsafe { if smc_exception_pending() { smc_exception_take() } else { 0 } };
        if exception == 0 {
            return Box::new(JsError { exception_message: "Uncaught error".into(), ..Default::default() });
        }
        Box::new(Self::from_handle(exception))
    }
}
