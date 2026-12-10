//! JNI entry points for the Android Kotlin host wrapper.
//!
//! Every exported JNI function contains Rust panics so they cannot unwind
//! through the JVM ABI. Runtime handles remain owned by the Kotlin wrapper.

use std::ffi::{CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Arc;

use jni::objects::{JByteArray, JFloatArray, JObject, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;

use crate::android_backend::AndroidBackend;
use crate::device_stream::{MAX_FRAME_BYTES, MAX_SENSOR_VALUES};
use crate::ffi::{
    mosh_runtime_eval, mosh_runtime_free, mosh_runtime_version,
    mosh_runtime_submit_camera_frame, mosh_runtime_submit_sensor_event, mosh_string_free, MoshRuntime,
};

fn java_string(env: &mut JNIEnv, value: impl Into<String>) -> jstring {
    env.new_string(value.into())
        .map(|value| value.into_raw())
        .unwrap_or(ptr::null_mut())
}

fn valid_rotation(degrees: jint) -> bool {
    matches!(degrees, 0 | 90 | 180 | 270)
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeCreate(
    mut env: JNIEnv,
    _this: JObject,
    host: JObject,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(backend) = AndroidBackend::new(&mut env, &host) else {
            return 0;
        };
        Box::into_raw(Box::new(MoshRuntime::with_backend(Arc::new(backend)))) as jlong
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeFree(
    _env: JNIEnv,
    _this: JObject,
    handle: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle != 0 {
            let runtime = handle as usize as *mut MoshRuntime;
            // SAFETY: Kotlin owns this handle and calls nativeFree exactly once.
            unsafe { mosh_runtime_free(runtime) };
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeEval(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    source: JString,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| {
        if handle == 0 {
            return java_string(&mut env, r#"{"ok":false,"error":"runtime handle is closed"}"#);
        }
        let source: String = match env.get_string(&source) {
            Ok(value) => value.into(),
            Err(_) => return java_string(&mut env, r#"{"ok":false,"error":"could not read source string"}"#),
        };
        let source = match CString::new(source) {
            Ok(source) => source,
            Err(_) => return java_string(&mut env, r#"{"ok":false,"error":"source contains a NUL character"}"#),
        };
        let runtime = handle as usize as *mut MoshRuntime;
        // SAFETY: Kotlin synchronizes evaluation and close and retains the handle.
        let output_ptr = unsafe { mosh_runtime_eval(runtime, source.as_ptr()) };
        if output_ptr.is_null() {
            return java_string(&mut env, r#"{"ok":false,"error":"Mosh returned a null result"}"#);
        }
        // SAFETY: output_ptr is an owned NUL-terminated string returned by the C ABI.
        let output = unsafe { CStr::from_ptr(output_ptr) }.to_string_lossy().into_owned();
        // SAFETY: release the ABI allocation exactly once after copying it.
        unsafe { mosh_string_free(output_ptr) };
        java_string(&mut env, output)
    }))
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeSubmitCameraFrame(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    width: jint,
    height: jint,
    rotation_degrees: jint,
    timestamp_ns: jlong,
    row_stride: jint,
    pixel_stride: jint,
    luma: JByteArray,
) -> jboolean {
    catch_unwind(AssertUnwindSafe(|| {
        if handle == 0 || width <= 0 || height <= 0 || !valid_rotation(rotation_degrees)
            || timestamp_ns < 0 || row_stride <= 0 || pixel_stride <= 0
        {
            return 0;
        }
        let array_len = match env.get_array_length(&luma) {
            Ok(length) if length > 0 && length as usize <= MAX_FRAME_BYTES => length,
            _ => return 0,
        };
        let bytes = match env.convert_byte_array(&luma) {
            Ok(bytes) if bytes.len() == array_len as usize => bytes,
            _ => return 0,
        };
        let runtime = handle as usize as *mut MoshRuntime;
        // SAFETY: Kotlin serializes this update against runtime close; bytes are
        // valid for the duration of the call and the C ABI copies them.
        unsafe {
            mosh_runtime_submit_camera_frame(
                runtime,
                width as u32,
                height as u32,
                rotation_degrees as u16,
                timestamp_ns as u64,
                row_stride as usize,
                pixel_stride as usize,
                bytes.as_ptr(),
                bytes.len(),
            ) as jboolean
        }
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeSubmitSensorEvent(
    mut env: JNIEnv, _this: JObject, handle: jlong, sensor_type: jint,
    timestamp_ns: jlong, accuracy: jint, values: JFloatArray,
) -> jboolean {
    catch_unwind(AssertUnwindSafe(|| {
        if handle == 0 || sensor_type <= 0 || timestamp_ns < 0 || accuracy < 0 { return 0; }
        let array_len = match env.get_array_length(&values) {
            Ok(length) if length > 0 && length as usize <= MAX_SENSOR_VALUES => length,
            _ => return 0,
        };
        let copied = match env.convert_float_array(&values) {
            Ok(values) if values.len() == array_len as usize => values,
            _ => return 0,
        };
        let runtime = handle as usize as *mut MoshRuntime;
        // SAFETY: Kotlin serializes this update against evaluation and close.
        unsafe {
            mosh_runtime_submit_sensor_event(runtime, sensor_type, timestamp_ns as u64,
                accuracy, copied.as_ptr(), copied.len()) as jboolean
        }
    })).unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_com_jusu_mosh_MoshRuntime_nativeVersion(
    mut env: JNIEnv,
    _this: JObject,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| {
        let version = mosh_runtime_version();
        if version.is_null() {
            return java_string(&mut env, "unknown");
        }
        // SAFETY: version is an owned NUL-terminated string returned by the C ABI.
        let output = unsafe { CStr::from_ptr(version) }.to_string_lossy().into_owned();
        // SAFETY: version is freed exactly once after copying.
        unsafe { mosh_string_free(version) };
        java_string(&mut env, output)
    }))
    .unwrap_or(ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_rotation_requires_an_exact_supported_value() {
        assert!(valid_rotation(0));
        assert!(valid_rotation(90));
        assert!(valid_rotation(180));
        assert!(valid_rotation(270));
        assert!(!valid_rotation(-90));
        assert!(!valid_rotation(45));
        assert!(!valid_rotation(360));
        assert!(!valid_rotation(65_536));
    }
}
