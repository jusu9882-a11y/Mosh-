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
    /// Invoke a declaration with the C double(double, double) scalar ABI.
    ///
    /// # Safety
    /// The loaded library and symbol must implement the exact declared signature.
    pub unsafe fn call_declared_f64_2(
        &self,
        declaration: &crate::c_abi::CFunctionDeclaration,
        arg0: f64,
        arg1: f64,
    ) -> Result<f64, String> {
        use crate::c_abi::CAbiType;
        if declaration.signature.parameters.as_slice() != [CAbiType::Double, CAbiType::Double]
            || declaration.signature.result != CAbiType::Double
        {
            return Err("declared C function signature is not supported by this call adapter; expected (CDouble, CDouble) -> CDouble".into());
        }
        let mut symbol = declaration.symbol.as_bytes().to_vec();
        symbol.push(0);
        let function = self.library.get::<unsafe extern "C" fn(c_double, c_double) -> c_double>(&symbol)
            .map_err(|error| error.to_string())?;
        Ok(function(arg0, arg1))
    }

    /// Invoke a declaration with the C int(int) scalar ABI.
    ///
    /// # Safety
    /// The loaded library and exported symbol must match the validated declaration.
    pub unsafe fn call_declared_i32_1(
        &self,
        declaration: &crate::c_abi::CFunctionDeclaration,
        argument: i32,
    ) -> Result<i32, String> {
        use crate::c_abi::CAbiType;
        if declaration.signature.parameters.as_slice() != [CAbiType::Int]
            || declaration.signature.result != CAbiType::Int
        {
            return Err("declared C function signature is not supported by this call adapter; expected CInt -> CInt".into());
        }
        let mut symbol = declaration.symbol.as_bytes().to_vec();
        symbol.push(0);
        self.call_i32_1(&symbol, argument)
    }

    /// Invoke a declaration with the C int(void) scalar ABI.
    ///
    /// # Safety
    /// The loaded library must be the library named by the declaration, and its
    /// exported symbol must really have the declared C signature.
    pub unsafe fn call_declared_i32_0(
        &self,
        declaration: &crate::c_abi::CFunctionDeclaration,
    ) -> Result<i32, String> {
        use crate::c_abi::CAbiType;
        if !declaration.signature.parameters.is_empty()
            || declaration.signature.result != CAbiType::Int
        {
            return Err("declared C function signature is not supported by this call adapter; expected () -> CInt".into());
        }
        let mut symbol = declaration.symbol.as_bytes().to_vec();
        symbol.push(0);
        self.call_i32_0(&symbol)
    }

    /// Invoke a declaration using the currently supported C double(double) ABI.
    ///
    /// # Safety
    /// The loaded library must be the library named by the declaration, and its
    /// exported symbol must really have the declared C signature. Metadata
    /// validation cannot prove that a native binary implements its declaration.
    pub unsafe fn call_declared_f64_1(
        &self,
        declaration: &crate::c_abi::CFunctionDeclaration,
        argument: f64,
    ) -> Result<f64, String> {
        use crate::c_abi::CAbiType;
        if declaration.signature.parameters.as_slice() != [CAbiType::Double]
            || declaration.signature.result != CAbiType::Double
        {
            return Err("declared C function signature is not supported by this call adapter; expected CDouble -> CDouble".into());
        }
        let mut symbol = declaration.symbol.as_bytes().to_vec();
        symbol.push(0);
        self.call_f64_1(&symbol, argument)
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
    fn invokes_a_function_through_validated_declaration_metadata() {
        use crate::c_abi::CFunctionDeclaration;
        let declaration = CFunctionDeclaration::new(
            "C", "libm.so.6", "cos", &["CDouble"], "CDouble",
        ).expect("valid declaration");
        let library = unsafe { CLibrary::open("libm.so.6") }.expect("load libm");
        let result = unsafe { library.call_declared_f64_1(&declaration, 0.0) }
            .expect("call declared function");
        assert!((result - 1.0).abs() < 1e-12);

        let wrong = CFunctionDeclaration::new("C", "libm.so.6", "cos", &["CInt"], "CInt")
            .expect("metadata is structurally valid");
        assert!(unsafe { library.call_declared_f64_1(&wrong, 1.0) }.unwrap_err().contains("expected CDouble"));
    }

    #[test]
    fn declared_integer_calls_reject_incompatible_signatures() {
        use crate::c_abi::CFunctionDeclaration;
        let library = unsafe { CLibrary::open("libc.so.6") }.expect("load libc");
        let declaration = CFunctionDeclaration::new("C", "libc.so.6", "abs", &["CInt"], "CInt")
            .expect("valid declaration");
        assert_eq!(unsafe { library.call_declared_i32_1(&declaration, -17) }.unwrap(), 17);
        let incompatible = CFunctionDeclaration::new("C", "libc.so.6", "abs", &["CDouble"], "CDouble")
            .expect("valid declaration metadata");
        assert!(unsafe { library.call_declared_i32_1(&incompatible, 1) }.unwrap_err().contains("expected CInt"));
    }

    #[test]
    fn declared_zero_argument_integer_calls_use_real_c_symbols() {
        use crate::c_abi::CFunctionDeclaration;
        let library = unsafe { CLibrary::open("libc.so.6") }.expect("load libc");
        let declaration = CFunctionDeclaration::new("C", "libc.so.6", "getpid", &[], "CInt")
            .expect("valid getpid declaration");
        assert!(unsafe { library.call_declared_i32_0(&declaration) }.unwrap() > 0);

        let incompatible = CFunctionDeclaration::new("C", "libc.so.6", "getpid", &["CInt"], "CInt")
            .expect("valid metadata shape");
        assert!(unsafe { library.call_declared_i32_0(&incompatible) }
            .unwrap_err().contains("expected () -> CInt"));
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
