//! Stable C ABI for embedding the Mosh interpreter.
//!
//! Returned strings are allocated by Mosh and must be released with
//! `mosh_string_free`. A runtime handle is single-threaded and must not be
//! evaluated and freed concurrently.

use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use crate::interpreter::Interpreter;
use crate::device_stream::{BoundedQueue, LumaFrame, SensorReading};
use std::sync::Mutex;
use crate::{lexer, parser, semantic, typecheck};

pub struct MoshRuntime {
    interpreter: Interpreter,
    latest_camera_frame: Mutex<Option<LumaFrame>>,
    latest_sensor_event: Mutex<Option<SensorReading>>,
    sensor_queue: std::sync::Arc<BoundedQueue<SensorReading>>,
}

impl MoshRuntime {
    pub fn with_backend(backend: std::sync::Arc<dyn crate::device::DeviceBackend>) -> Self {
        let sensor_queue = std::sync::Arc::new(BoundedQueue::new(64).expect("nonzero sensor queue capacity"));
        let mut interpreter = Interpreter::with_device_backend(backend);
        interpreter.set_sensor_queue(sensor_queue.clone());
        Self {
            interpreter,
            latest_camera_frame: Mutex::new(None),
            latest_sensor_event: Mutex::new(None),
            sensor_queue,
        }
    }
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character < ' ' => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped
}

fn json_success(value: &str) -> String {
    format!("{{\"ok\":true,\"value\":\"{}\"}}", json_escape(value))
}

fn json_error(message: &str) -> String {
    format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(message))
}

fn into_c_string(value: String) -> *mut c_char {
    CString::new(value)
        .map(CString::into_raw)
        .unwrap_or(ptr::null_mut())
}

/// Create an interpreter runtime using the default backend for this platform.
///
/// # Safety
/// The returned handle must eventually be released with `mosh_runtime_free`.
#[no_mangle]
pub extern "C" fn mosh_runtime_new() -> *mut MoshRuntime {
    catch_unwind(|| {
        let sensor_queue = std::sync::Arc::new(BoundedQueue::new(64).expect("nonzero sensor queue capacity"));
        let mut interpreter = Interpreter::new();
        interpreter.set_sensor_queue(sensor_queue.clone());
        Box::into_raw(Box::new(MoshRuntime {
            interpreter,
            latest_camera_frame: Mutex::new(None),
            latest_sensor_event: Mutex::new(None),
            sensor_queue,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Destroy a runtime created by `mosh_runtime_new`.
///
/// # Safety
/// `runtime` must be null or a live handle returned by `mosh_runtime_new`.
/// It must not be used again after this call.
#[no_mangle]
pub unsafe extern "C" fn mosh_runtime_free(runtime: *mut MoshRuntime) {
    if runtime.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: upheld by this function's caller contract.
        let boxed = Box::from_raw(runtime);
        boxed.sensor_queue.close();
        drop(boxed);
    }));
}

/// Evaluate one complete Mosh source string and return a JSON result.
///
/// The returned JSON has either `{"ok":true,"value":"..."}` or
/// `{"ok":false,"error":"..."}`. The returned C string must be released
/// with `mosh_string_free`.
///
/// # Safety
/// `runtime` must be a live handle from `mosh_runtime_new`. `source` must
/// point to a valid NUL-terminated UTF-8 string for the duration of this call.
/// Calls using the same runtime must be serialized by the host.
#[no_mangle]
pub unsafe extern "C" fn mosh_runtime_eval(
    runtime: *mut MoshRuntime,
    source: *const c_char,
) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
    if runtime.is_null() {
        return into_c_string(json_error("runtime handle is null"));
    }
    if source.is_null() {
        return into_c_string(json_error("source pointer is null"));
    }

    let evaluated = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: pointer validity and lifetime are part of the caller contract.
        let source = CStr::from_ptr(source)
            .to_str()
            .map_err(|error| format!("source is not valid UTF-8: {error}"))?;
        let tokens = lexer::tokenize(source).map_err(|error| error.to_string())?;
        let program = parser::parse(&tokens).map_err(|error| error.to_string())?;
        semantic::analyze(&program).map_err(|errors| errors.into_iter().map(|error| error.to_string()).collect::<Vec<_>>().join("\n"))?;
        typecheck::check(&program).map_err(|errors| errors.into_iter().map(|error| error.to_string()).collect::<Vec<_>>().join("\\n"))?;
        // SAFETY: runtime validity is part of the caller contract; calls must be serialized.
        let result = (*runtime)
            .interpreter
            .execute(&program)
            .map_err(|error| error.to_string())?;
        Ok::<String, String>(result.to_string())
    }));

    match evaluated {
        Ok(Ok(value)) => into_c_string(json_success(&value)),
        Ok(Err(error)) => into_c_string(json_error(&error)),
        Err(_) => into_c_string(json_error("internal panic was caught at the Mosh C ABI boundary")),
    }
    }))
    .unwrap_or(ptr::null_mut())
}

/// Submit an owned camera luminance frame from a platform host. The frame is
/// validated and copied into the runtime; no JNI or CameraX memory is retained.
///
/// # Safety
/// runtime must be live. luma must reference luma_len readable bytes for this
/// call. The host must serialize this operation with evaluation and destruction.
#[no_mangle]
pub unsafe extern "C" fn mosh_runtime_submit_camera_frame(
    runtime: *mut MoshRuntime, width: u32, height: u32, rotation_degrees: u16,
    timestamp_ns: u64, row_stride: usize, pixel_stride: usize,
    luma: *const u8, luma_len: usize,
) -> bool {
    if runtime.is_null() || luma.is_null() || luma_len == 0 || luma_len > crate::device_stream::MAX_FRAME_BYTES { return false; }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: pointer validity is part of the caller contract.
        let bytes = std::slice::from_raw_parts(luma, luma_len).to_vec();
        let Ok(frame) = LumaFrame::new(width, height, rotation_degrees, timestamp_ns, row_stride, pixel_stride, bytes) else { return false; };
        let guard = (*runtime).latest_camera_frame.lock();
        match guard {
            Ok(mut slot) => { *slot = Some(frame.clone()); (*runtime).interpreter.set_camera_frame(Some(frame)); true }
            Err(poisoned) => { *poisoned.into_inner() = Some(frame.clone()); (*runtime).interpreter.set_camera_frame(Some(frame)); true }
        }
    })).unwrap_or(false)
}

/// Clone the latest validated camera frame for a runtime consumer.
pub fn latest_camera_frame(runtime: &MoshRuntime) -> Option<LumaFrame> {
    runtime.latest_camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// Submit a copied platform sensor event to the runtime.
///
/// # Safety
/// runtime must be live and values must point to values_len readable floats.
/// The host must serialize submission with evaluation and destruction.
#[no_mangle]
pub unsafe extern "C" fn mosh_runtime_submit_sensor_event(
    runtime: *mut MoshRuntime, sensor_type: i32, timestamp_ns: u64,
    accuracy: i32, values: *const f32, values_len: usize,
) -> bool {
    if runtime.is_null() || values.is_null() || values_len == 0 || values_len > crate::device_stream::MAX_SENSOR_VALUES {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: pointer validity is part of this function's caller contract.
        let copied = std::slice::from_raw_parts(values, values_len).to_vec();
        let Ok(event) = SensorReading::new(sensor_type, timestamp_ns, accuracy, copied) else { return false; };
        let slot = &(*runtime).latest_sensor_event;
        match slot.lock() {
            Ok(mut guard) => *guard = Some(event.clone()),
            Err(poisoned) => *poisoned.into_inner() = Some(event.clone()),
        }
        (*runtime).interpreter.set_sensor_event(Some(event.clone()));
        (*runtime).sensor_queue.push(event);
        true
    })).unwrap_or(false)
}

/// Clone the latest validated sensor event for a runtime consumer.
pub fn latest_sensor_event(runtime: &MoshRuntime) -> Option<SensorReading> {
    runtime.latest_sensor_event.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// Return the Mosh runtime version as an owned C string.
///
/// # Safety
/// The returned string must be released with `mosh_string_free`.
#[no_mangle]
pub extern "C" fn mosh_runtime_version() -> *mut c_char {
    catch_unwind(|| into_c_string(env!("CARGO_PKG_VERSION").to_owned()))
        .unwrap_or(ptr::null_mut())
}

/// Release a string returned by any Mosh C ABI function.
///
/// # Safety
/// `value` must be null or a pointer previously returned by a Mosh C ABI
/// function and not already released.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_free(value: *mut c_char) {
    if value.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: upheld by this function's caller contract.
        drop(CString::from_raw(value));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn native_sensor_event_submission_reaches_mosh_device_namespace() {
        let runtime = mosh_runtime_new();
        let values = [0.25f32, -1.5, 9.81];
        // SAFETY: runtime and values remain valid for this call.
        assert!(unsafe { mosh_runtime_submit_sensor_event(runtime, 1, 1234, 3, values.as_ptr(), values.len()) });
        let event = latest_sensor_event(unsafe { &*runtime }).unwrap();
        assert_eq!(event.sensor_type, 1);
        assert_eq!(event.timestamp_ns, 1234);
        assert_eq!(event.accuracy, 3);
        assert_eq!(event.values, values);
        let queued_source = CString::new("device.sensors.next(0)").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let queued_output = unsafe { mosh_runtime_eval(runtime, queued_source.as_ptr()) };
        // SAFETY: queued_output is an owned C string returned by the ABI.
        let queued_json = unsafe { CStr::from_ptr(queued_output) }.to_str().unwrap().to_owned();
        assert!(queued_json.contains("9.81"), "{queued_json}");
        // SAFETY: release the queued result exactly once.
        unsafe { mosh_string_free(queued_output); }
        let source = CString::new("device.sensors.latest()").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        // SAFETY: output is an owned C string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap().to_owned();
        assert!(json.contains("type"), "{json}");
        assert!(json.contains("accuracy"), "{json}");
        assert!(json.contains("9.81"), "{json}");
        // SAFETY: release both allocations exactly once.
        unsafe { mosh_string_free(output); mosh_runtime_free(runtime); }
    }

    #[test]
    fn invalid_sensor_events_do_not_replace_the_last_valid_reading() {
        let runtime = mosh_runtime_new();
        let valid = [1.0f32, 2.0, 3.0];
        let invalid = [f32::NAN];
        // SAFETY: runtime and arrays remain valid during these calls.
        assert!(unsafe { mosh_runtime_submit_sensor_event(runtime, 1, 10, 3, valid.as_ptr(), valid.len()) });
        assert!(!unsafe { mosh_runtime_submit_sensor_event(runtime, 1, 11, 3, invalid.as_ptr(), invalid.len()) });
        assert!(!unsafe { mosh_runtime_submit_sensor_event(runtime, 0, 12, 3, valid.as_ptr(), valid.len()) });
        assert_eq!(latest_sensor_event(unsafe { &*runtime }).unwrap().timestamp_ns, 10);
        // SAFETY: runtime is freed exactly once.
        unsafe { mosh_runtime_free(runtime) };
    }

    #[test]
    fn native_camera_frame_submission_validates_and_replaces_owned_snapshot() {
        let runtime = mosh_runtime_new();
        let first = [10u8, 20, 30, 40];
        // SAFETY: runtime is live and first remains readable for this call.
        assert!(unsafe { mosh_runtime_submit_camera_frame(runtime, 2, 2, 90, 123, 2, 1, first.as_ptr(), first.len()) });
        let snapshot = latest_camera_frame(unsafe { &*runtime }).unwrap();
        assert_eq!(snapshot.width, 2);
        assert_eq!(snapshot.rotation_degrees, 90);
        assert_eq!(snapshot.luma, first);
        // Invalid frame layout must not replace the last valid frame.
        // SAFETY: runtime is live and first remains readable for this call.
        assert!(!unsafe { mosh_runtime_submit_camera_frame(runtime, 2, 2, 45, 124, 2, 1, first.as_ptr(), first.len()) });
        assert_eq!(latest_camera_frame(unsafe { &*runtime }).unwrap().timestamp_ns, 123);
        // SAFETY: runtime is freed exactly once.
        unsafe { mosh_runtime_free(runtime) };
    }
    #[test]
    fn mosh_source_can_read_camera_frame_metadata_and_pixels() {
        let runtime = mosh_runtime_new();
        let pixels = [10u8, 20, 30, 40];
        // SAFETY: runtime is live and pixels remains readable during submission.
        assert!(unsafe { mosh_runtime_submit_camera_frame(runtime, 2, 2, 0, 500, 2, 1, pixels.as_ptr(), pixels.len()) });
        let source = CString::new(concat!("device.camera.pixel(1, 1)", "\n")).unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        // SAFETY: output is a valid owned C string from the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap().to_owned();
        assert!(json.contains("\"value\":\"40\""), "{json}");
        // SAFETY: release both ABI allocations exactly once.
        unsafe { mosh_string_free(output); mosh_runtime_free(runtime); }
    }
    #[test]
    fn c_abi_creates_evaluates_and_frees_a_runtime() {
        let runtime = mosh_runtime_new();
        assert!(!runtime.is_null());
        let source = CString::new("let answer = 40 + 2\nanswer\n").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        assert!(!output.is_null());
        // SAFETY: output is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"value\":\"42\""));
        // SAFETY: output and runtime are each freed exactly once.
        unsafe {
            mosh_string_free(output);
            mosh_runtime_free(runtime);
        }
    }

    #[test]
    fn c_abi_rejects_undefined_names_before_interpreter_execution() {
        let runtime = mosh_runtime_new();
        let source = CString::new("missing_name\n").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        // SAFETY: output is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("use of undefined name"), "{json}");
        // SAFETY: output and runtime are each freed exactly once.
        unsafe { mosh_string_free(output); mosh_runtime_free(runtime); }
    }

    #[test]
    fn c_abi_rejects_static_type_errors_before_mutating_runtime_state() {
        let runtime = mosh_runtime_new();
        let invalid = CString::new("let invalid: Int = \"not an integer\"\n").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, invalid.as_ptr()) };
        // SAFETY: output is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("expected Int") || json.contains("type mismatch"), "{json}");
        // SAFETY: release output before the next call.
        unsafe { mosh_string_free(output); }
        let valid = CString::new("let answer = 40 + 2\nanswer\n").unwrap();
        // SAFETY: runtime and source are valid for this call.
        let output = unsafe { mosh_runtime_eval(runtime, valid.as_ptr()) };
        // SAFETY: output is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("\"ok\":true"), "{json}");
        assert!(json.contains("\"value\":\"42\""), "{json}");
        // SAFETY: output and runtime are each freed exactly once.
        unsafe { mosh_string_free(output); mosh_runtime_free(runtime); }
    }

    #[test]
    fn c_abi_returns_json_errors_for_invalid_source_and_null_handles() {
        let runtime = mosh_runtime_new();
        let source = CString::new("let = broken\n").unwrap();
        // SAFETY: runtime and source are valid.
        let output = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        // SAFETY: output is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("\"ok\":false"));
        // SAFETY: output and runtime are each freed exactly once.
        unsafe {
            mosh_string_free(output);
            mosh_runtime_free(runtime);
        }
        // SAFETY: null is explicitly accepted by the ABI.
        let null_result = unsafe { mosh_runtime_eval(ptr::null_mut(), source.as_ptr()) };
        // SAFETY: result is a valid owned string returned by the ABI.
        let json = unsafe { CStr::from_ptr(null_result) }.to_str().unwrap();
        assert!(json.contains("runtime handle is null"));
        // SAFETY: null_result is freed exactly once.
        unsafe { mosh_string_free(null_result) };
    }

    #[test]
    fn c_abi_rejects_null_source_and_null_camera_arguments() {
        let runtime = mosh_runtime_new();
        assert!(!runtime.is_null());

        // SAFETY: null source is explicitly rejected before dereferencing.
        let output = unsafe { mosh_runtime_eval(runtime, ptr::null()) };
        assert!(!output.is_null());
        // SAFETY: output is owned by the C ABI and released exactly once.
        let json = unsafe { CStr::from_ptr(output) }.to_str().unwrap();
        assert!(json.contains("source pointer is null"), "{json}");
        unsafe { mosh_string_free(output) };

        // SAFETY: null runtime and null data are explicitly rejected.
        assert!(!unsafe {
            mosh_runtime_submit_camera_frame(
                ptr::null_mut(), 1, 1, 0, 0, 1, 1, [1u8].as_ptr(), 1
            )
        });
        // SAFETY: runtime is live; null pixel pointer is rejected before use.
        assert!(!unsafe {
            mosh_runtime_submit_camera_frame(
                runtime, 1, 1, 0, 0, 1, 1, ptr::null(), 1
            )
        });
        // SAFETY: runtime was created by this test and is freed exactly once.
        unsafe { mosh_runtime_free(runtime) };
    }

}
