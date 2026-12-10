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
