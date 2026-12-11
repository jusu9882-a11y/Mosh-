//! Stable C-callable entry points for the owned Mosh string runtime.
//!
//! The ABI value is `RuntimeString`: a repr(C) header containing a UTF-8
//! data pointer, byte length, and allocation capacity. The payload is allocated
//! and freed by this runtime; callers must never free its data with another
//! allocator. Output pointers must address uninitialized storage. Every
//! successfully initialized value must be passed to `mosh_string_drop` once.

use crate::runtime::RuntimeString;
use std::ptr;

/// Construct an owned runtime string by copying UTF-8 bytes.
///
/// Returns 0 on success, 1 for invalid pointers, and 2 for invalid UTF-8.
///
/// # Safety
/// If `len` is nonzero, `data` must point to `len` readable bytes. `out`
/// must point to writable, properly aligned, uninitialized RuntimeString
/// storage and must not overlap the input byte range.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_new(
    data: *const u8,
    len: usize,
    out: *mut RuntimeString,
) -> i32 {
    if out.is_null() || (len != 0 && data.is_null()) {
        return 1;
    }

    let bytes = if len == 0 {
        &[]
    } else {
        // SAFETY: the caller guarantees a readable range of len bytes.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    let value = match std::str::from_utf8(bytes) {
        Ok(value) => RuntimeString::new(value),
        Err(_) => return 2,
    };

    // SAFETY: the caller guarantees out is aligned writable uninitialized
    // storage and does not overlap the input bytes.
    unsafe { ptr::write(out, value) };
    0
}

/// Clone an owned runtime string into caller-provided uninitialized storage.
///
/// Returns 0 on success and 1 for invalid pointers or identical input/output.
///
/// # Safety
/// `source` must point to a live RuntimeString. `out` must point to
/// writable, properly aligned, uninitialized RuntimeString storage.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_clone(
    source: *const RuntimeString,
    out: *mut RuntimeString,
) -> i32 {
    if source.is_null() || out.is_null() || source == out.cast_const() {
        return 1;
    }

    // SAFETY: the caller guarantees source points to a live RuntimeString.
    let value = unsafe { (&*source).clone() };
    // SAFETY: the caller guarantees out is writable uninitialized storage.
    unsafe { ptr::write(out, value) };
    0
}

/// Concatenate two live owned strings into caller-provided uninitialized storage.
///
/// Returns 0 on success and 1 for invalid pointers/aliasing, or 3 if the
/// combined byte length overflows usize.
///
/// # Safety
/// `left` and `right` must point to live RuntimeString values. `out`
/// must point to writable, properly aligned, uninitialized RuntimeString
/// storage and must not alias either input.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_concat(
    left: *const RuntimeString,
    right: *const RuntimeString,
    out: *mut RuntimeString,
) -> i32 {
    if left.is_null() || right.is_null() || out.is_null()
        || out == left.cast_mut() || out == right.cast_mut()
    {
        return 1;
    }

    // SAFETY: the caller guarantees both inputs are live strings.
    let left = unsafe { &*left };
    // SAFETY: the caller guarantees both inputs are live strings.
    let right = unsafe { &*right };
    let Some(total_len) = left.len().checked_add(right.len()) else {
        return 3;
    };

    let mut bytes = Vec::with_capacity(total_len);
    bytes.extend_from_slice(left.as_str().as_bytes());
    bytes.extend_from_slice(right.as_str().as_bytes());
    let len = bytes.len();
    let capacity = bytes.capacity();
    let data = bytes.as_mut_ptr();
    std::mem::forget(bytes);

    // SAFETY: bytes came from a Vec<u8>, and concatenating valid UTF-8
    // strings preserves UTF-8 validity. Ownership transfers exactly once.
    let value = unsafe { RuntimeString::from_raw_parts(data, len, capacity) }
        .expect("concatenating valid UTF-8 strings remains valid UTF-8");
    // SAFETY: the caller guarantees out is uninitialized writable storage.
    unsafe { ptr::write(out, value) };
    0
}

/// Compare two live owned strings by their UTF-8 contents.
///
/// Returns 1 when equal, 0 when different or when either pointer is null.
///
/// # Safety
/// Every non-null input must point to a live RuntimeString.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_equal(
    left: *const RuntimeString,
    right: *const RuntimeString,
) -> i32 {
    if left.is_null() || right.is_null() {
        return 0;
    }
    // SAFETY: the caller guarantees non-null inputs point to live strings.
    if unsafe { (&*left).as_str() == (&*right).as_str() } { 1 } else { 0 }
}

/// Destroy one initialized runtime string.
///
/// # Safety
/// `value` must point to a live RuntimeString that has not already been
/// dropped or transferred. Passing null is permitted and does nothing.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_drop(value: *mut RuntimeString) {
    if !value.is_null() {
        // SAFETY: the caller guarantees unique ownership of a live value.
        unsafe { ptr::drop_in_place(value) };
    }
}

/// Return the UTF-8 byte length of a live runtime string.
///
/// # Safety
/// `value` must point to a live RuntimeString.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_len(value: *const RuntimeString) -> usize {
    if value.is_null() {
        return 0;
    }
    // SAFETY: the caller guarantees value points to a live RuntimeString.
    unsafe { (&*value).len() }
}

/// Return a borrowed pointer to a live runtime string's UTF-8 bytes.
///
/// The pointer remains valid only while the owning RuntimeString remains alive
/// and is not mutated or dropped.
///
/// # Safety
/// `value` must point to a live RuntimeString.
#[no_mangle]
pub unsafe extern "C" fn mosh_string_data(value: *const RuntimeString) -> *const u8 {
    if value.is_null() {
        return ptr::null();
    }
    // SAFETY: the caller guarantees value points to a live RuntimeString.
    unsafe { (&*value).as_ptr() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_constructs_clones_reads_and_drops_owned_strings() {
        let source = "Mosh 🦀";
        let mut original = std::mem::MaybeUninit::<RuntimeString>::uninit();
        // SAFETY: source is readable and original is uninitialized output storage.
        let status = unsafe {
            mosh_string_new(source.as_ptr(), source.len(), original.as_mut_ptr())
        };
        assert_eq!(status, 0);
        // Keep ownership in MaybeUninit so the explicit C ABI drop is the
        // only destructor invocation in this test.
        assert_eq!(unsafe { mosh_string_len(original.as_ptr()) }, source.len());
        let bytes = unsafe {
            std::slice::from_raw_parts(mosh_string_data(original.as_ptr()), source.len())
        };
        assert_eq!(bytes, source.as_bytes());

        let mut cloned = std::mem::MaybeUninit::<RuntimeString>::uninit();
        // SAFETY: original is live and cloned is uninitialized output storage.
        assert_eq!(unsafe { mosh_string_clone(original.as_ptr(), cloned.as_mut_ptr()) }, 0);
        // SAFETY: successful clone initialized cloned; it remains owned by the
        // ABI test until explicitly destroyed below.
        assert_eq!(unsafe { (&*cloned.as_ptr()).as_str() }, source);

        // SAFETY: both output slots contain live values with unique ownership.
        unsafe {
            mosh_string_drop(original.as_mut_ptr());
            mosh_string_drop(cloned.as_mut_ptr());
        }
    }

    #[test]
    fn c_abi_concatenates_and_compares_owned_strings() {
        let left = RuntimeString::new("Mosh ");
        let right = RuntimeString::new("🦀");
        let mut joined = std::mem::MaybeUninit::<RuntimeString>::uninit();

        // SAFETY: inputs are live; joined is uninitialized output storage.
        assert_eq!(unsafe { mosh_string_concat(&left, &right, joined.as_mut_ptr()) }, 0);
        // SAFETY: successful concat initialized joined.
        assert_eq!(unsafe { (&*joined.as_ptr()).as_str() }, "Mosh 🦀");
        // SAFETY: all three inputs are live for the duration of each call.
        assert_eq!(unsafe { mosh_string_equal(joined.as_ptr(), joined.as_ptr()) }, 1);
        assert_eq!(unsafe { mosh_string_equal(&left, &right) }, 0);
        assert_eq!(unsafe { mosh_string_equal(ptr::null(), &right) }, 0);

        // SAFETY: joined contains one live value with unique ownership.
        unsafe { mosh_string_drop(joined.as_mut_ptr()) };
    }

    #[test]
    fn c_abi_rejects_invalid_utf8_and_null_input() {
        let mut output = std::mem::MaybeUninit::<RuntimeString>::uninit();
        let invalid = [0xff_u8];
        // SAFETY: invalid points to one readable byte; output is uninitialized.
        assert_eq!(unsafe { mosh_string_new(invalid.as_ptr(), 1, output.as_mut_ptr()) }, 2);
        // SAFETY: null is allowed only for a zero-length input; output is uninitialized.
        assert_eq!(unsafe { mosh_string_new(ptr::null(), 1, output.as_mut_ptr()) }, 1);
        assert_eq!(unsafe { mosh_string_new(ptr::null(), 0, output.as_mut_ptr()) }, 0);
        // SAFETY: successful construction initialized output.
        assert_eq!(unsafe { (&*output.as_ptr()).as_str() }, "");
        // SAFETY: output contains a live value with unique ownership.
        unsafe { mosh_string_drop(output.as_mut_ptr()) };
    }
}
