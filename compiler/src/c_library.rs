//! Explicit unsafe boundary for loading and calling native C libraries.
//!
//! The caller must supply the exact C symbol name and matching ABI signature.
//! A wrong signature, invalid pointer, or violated C-side contract can cause
//! undefined behavior. Only fixed scalar signatures are exposed here.

use libloading::Library;
use std::ffi::{c_double, c_int};

/// A loaded native library. The handle stays alive for the lifetime of this value.
pub struct CLibrary {
    library: Library,
}

impl CLibrary {
    /// Load a native shared library.
    ///
    /// # Safety
    /// Loading a library executes platform loader behavior and makes its exported
    /// symbols available to unsafe calls. The caller must trust the library.
    pub unsafe fn open(path: &str) -> Result<Self, String> {
        let library = Library::new(path).map_err(|error| error.to_string())?;
        Ok(Self { library })
    }

    /// Call a C function with signature int name(void).
    ///
    /// # Safety
    /// name must identify a function with exactly this signature.
    pub unsafe fn call_i32_0(&self, name: &[u8]) -> Result<i32, String> {
        let function = self.library.get::<unsafe extern "C" fn() -> c_int>(name)
            .map_err(|error| error.to_string())?;
        Ok(function())
    }

    /// Call a C function with signature int name(int).
    ///
    /// # Safety
    /// name must identify a function with exactly this signature.
    pub unsafe fn call_i32_1(&self, name: &[u8], arg0: i32) -> Result<i32, String> {
        let function = self.library.get::<unsafe extern "C" fn(c_int) -> c_int>(name)
            .map_err(|error| error.to_string())?;
        Ok(function(arg0))
    }

    /// Call a C function with signature int name(int, int).
    ///
    /// # Safety
    /// name must identify a function with exactly this signature.
    pub unsafe fn call_i32_2(&self, name: &[u8], arg0: i32, arg1: i32) -> Result<i32, String> {
        let function = self.library.get::<unsafe extern "C" fn(c_int, c_int) -> c_int>(name)
            .map_err(|error| error.to_string())?;
        Ok(function(arg0, arg1))
    }

    /// Call a C function with signature double name(double).
    ///
    /// # Safety
    /// name must identify a function with exactly this signature.
    pub unsafe fn call_f64_1(&self, name: &[u8], arg0: f64) -> Result<f64, String> {
        let function = self.library.get::<unsafe extern "C" fn(c_double) -> c_double>(name)
            .map_err(|error| error.to_string())?;
        Ok(function(arg0))
    }

    /// Call a C function with signature void name(void).
    ///
    /// # Safety
    /// name must identify a function with exactly this signature.
    pub unsafe fn call_void_0(&self, name: &[u8]) -> Result<(), String> {
        let function = self.library.get::<unsafe extern "C" fn()>(name)
            .map_err(|error| error.to_string())?;
        function();
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::CLibrary;

    #[test]
    fn loads_real_system_library_and_calls_exported_c_function() {
        // Linux libm exports cos with the standard C double(double) signature.
        let library = unsafe { CLibrary::open("libm.so.6") }
            .expect("load the system math library");
        let result = unsafe { library.call_f64_1(b"cos\0", 0.0) }
            .expect("resolve and call abs");
        assert!((result - 1.0).abs() < 1e-12);
    }

    #[test]
    fn missing_symbol_returns_error_instead_of_panicking() {
        let library = unsafe { CLibrary::open("libm.so.6") }
            .expect("load the system math library");
        let error = unsafe { library.call_i32_1(b"mosh_symbol_that_does_not_exist\0", 1) }
            .expect_err("missing symbols must be reported");
        assert!(!error.is_empty());
    }
}
