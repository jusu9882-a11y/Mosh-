//! Validation primitives for the Mosh-to-C calling convention.
//!
//! This module deliberately models only stable scalar ABI types at this stage.
//! Aggregate layouts, variadic functions, callbacks, and raw-pointer ownership
//! require separate explicit contracts before they can be exposed to Mosh code.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CAbiType {
    Void, Bool, Char, UChar, Short, UShort, Int, UInt, LongLong, ULongLong,
    Size, Float, Double, Pointer,
}

impl CAbiType {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "CVoid" => Some(Self::Void), "CBool" => Some(Self::Bool),
            "CChar" => Some(Self::Char), "CUChar" => Some(Self::UChar),
            "CShort" => Some(Self::Short), "CUShort" => Some(Self::UShort),
            "CInt" => Some(Self::Int), "CUInt" => Some(Self::UInt),
            "CLongLong" => Some(Self::LongLong), "CULongLong" => Some(Self::ULongLong),
            "CSize" => Some(Self::Size), "CFloat" => Some(Self::Float),
            "CDouble" => Some(Self::Double), "CPtr" => Some(Self::Pointer),
            _ => None,
        }
    }

    pub const fn is_valid_parameter(self) -> bool { !matches!(self, Self::Void) }
    pub const fn requires_unsafe(self) -> bool { matches!(self, Self::Pointer) }
}

/// A checked, target-native scalar ready to be passed across a C ABI boundary.
/// Values are normalized to the exact width of the declared C type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CAbiScalar {
    Signed(i64),
    Unsigned(u64),
    Float(f64),
    Bool(bool),
    Pointer(usize),
    Void,
}

impl CAbiType {
    /// Validate and normalize a scalar argument or return value for this ABI type.
    /// Pointer values are represented as addresses and must only be used by an
    /// unsafe FFI call site; this method does not establish pointer validity.
    pub fn marshal_scalar(self, value: CAbiScalar) -> Result<CAbiScalar, CAbiSignatureError> {
        use CAbiScalar as V;
        let mismatch = || CAbiSignatureError {
            message: format!("value {value:?} is incompatible with C ABI type {self:?}"),
        };
        match (self, value) {
            (Self::Void, V::Void) => Ok(V::Void),
            (Self::Bool, V::Bool(v)) => Ok(V::Bool(v)),
            (Self::Char, V::Signed(v)) => {
                let v = std::ffi::c_char::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Signed(v as i64))
            }
            (Self::UChar, V::Unsigned(v)) => {
                let v = u8::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Unsigned(v as u64))
            }
            (Self::Short, V::Signed(v)) => {
                let v = i16::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Signed(v as i64))
            }
            (Self::UShort, V::Unsigned(v)) => {
                let v = u16::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Unsigned(v as u64))
            }
            (Self::Int, V::Signed(v)) => {
                let v = i32::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Signed(v as i64))
            }
            (Self::UInt, V::Unsigned(v)) => {
                let v = u32::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Unsigned(v as u64))
            }
            (Self::LongLong, V::Signed(v)) => Ok(V::Signed(v)),
            (Self::ULongLong, V::Unsigned(v)) => Ok(V::Unsigned(v)),
            (Self::Size, V::Unsigned(v)) => {
                let v = usize::try_from(v).map_err(|_| mismatch())?;
                Ok(V::Unsigned(v as u64))
            }
            (Self::Float, V::Float(v)) => Ok(V::Float((v as f32) as f64)),
            (Self::Double, V::Float(v)) => Ok(V::Float(v)),
            (Self::Pointer, V::Pointer(v)) => Ok(V::Pointer(v)),
            _ => Err(mismatch()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CAbiSignatureError { pub message: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CAbiSignature {
    pub parameters: Vec<CAbiType>,
    pub result: CAbiType,
}

impl CAbiSignature {
    pub fn new(parameters: &[&str], result: &str) -> Result<Self, CAbiSignatureError> {
        let result = CAbiType::parse(result).ok_or_else(|| CAbiSignatureError {
            message: format!("unsupported C ABI return type '{result}'"),
        })?;
        let mut parsed = Vec::with_capacity(parameters.len());
        for (index, name) in parameters.iter().enumerate() {
            let ty = CAbiType::parse(name).ok_or_else(|| CAbiSignatureError {
                message: format!("unsupported C ABI parameter type '{name}' at position {}", index + 1),
            })?;
            if !ty.is_valid_parameter() {
                return Err(CAbiSignatureError {
                    message: format!("CVoid is not valid for C ABI parameter {}", index + 1),
                });
            }
            parsed.push(ty);
        }
        Ok(Self { parameters: parsed, result })
    }

    pub fn requires_unsafe(&self) -> bool {
        self.result.requires_unsafe() || self.parameters.iter().any(|ty| ty.requires_unsafe())
    }
}

#[cfg(test)]
mod tests {
    use super::{CAbiSignature, CAbiType};

    #[test]
    fn parses_supported_fixed_width_c_scalar_types() {
        assert_eq!(CAbiType::parse("CInt"), Some(CAbiType::Int));
        assert_eq!(CAbiType::parse("CULongLong"), Some(CAbiType::ULongLong));
        assert_eq!(CAbiType::parse("CDouble"), Some(CAbiType::Double));
        assert_eq!(CAbiType::parse("not_a_c_type"), None);
    }

    #[test]
    fn accepts_scalar_c_function_signatures() {
        let signature = CAbiSignature::new(&["CInt", "CDouble", "CBool"], "CLongLong")
            .expect("valid C signature");
        assert_eq!(signature.parameters.len(), 3);
        assert_eq!(signature.result, CAbiType::LongLong);
        assert!(!signature.requires_unsafe());
    }

    #[test]
    fn rejects_void_parameters_and_unknown_types() {
        assert!(CAbiSignature::new(&["CVoid"], "CInt").unwrap_err().message.contains("CVoid is not valid"));
        assert!(CAbiSignature::new(&["Mystery"], "CInt").unwrap_err().message.contains("unsupported C ABI parameter"));
        assert!(CAbiSignature::new(&[], "Mystery").unwrap_err().message.contains("unsupported C ABI return"));
    }

    #[test]
    fn raw_pointers_are_explicitly_marked_unsafe() {
        let signature = CAbiSignature::new(&["CPtr"], "CInt").unwrap();
        assert!(signature.requires_unsafe());
    }

    #[test]
    fn void_is_allowed_only_as_a_return_type() {
        let signature = CAbiSignature::new(&[], "CVoid").unwrap();
        assert_eq!(signature.result, CAbiType::Void);
    }
    #[test]
    fn scalar_marshalling_checks_widths_and_normalizes_values() {
        use super::CAbiScalar as V;
        assert_eq!(CAbiType::Int.marshal_scalar(V::Signed(i32::MAX as i64)), Ok(V::Signed(i32::MAX as i64)));
        assert!(CAbiType::Int.marshal_scalar(V::Signed(i32::MAX as i64 + 1)).is_err());
        assert!(CAbiType::UChar.marshal_scalar(V::Unsigned(256)).is_err());
        assert_eq!(CAbiType::Float.marshal_scalar(V::Float(1.1)), Ok(V::Float((1.1f64 as f32) as f64)));
        assert!(CAbiType::Bool.marshal_scalar(V::Signed(1)).is_err());
    }

    #[test]
    fn void_and_pointer_marshalling_are_explicit() {
        use super::CAbiScalar as V;
        assert_eq!(CAbiType::Void.marshal_scalar(V::Void), Ok(V::Void));
        assert_eq!(CAbiType::Pointer.marshal_scalar(V::Pointer(0x1234)), Ok(V::Pointer(0x1234)));
        assert!(CAbiType::Pointer.marshal_scalar(V::Unsigned(0x1234)).is_err());
        assert!(CAbiType::Void.marshal_scalar(V::Signed(0)).is_err());
    }

}


/// Validated metadata for one external C function declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CFunctionDeclaration {
    pub library: String,
    pub symbol: String,
    pub signature: CAbiSignature,
}

impl CFunctionDeclaration {
    pub fn new(
        abi: &str,
        library: &str,
        symbol: &str,
        parameters: &[&str],
        result: &str,
    ) -> Result<Self, CAbiSignatureError> {
        if abi != "C" {
            return Err(CAbiSignatureError { message: format!("unsupported external ABI '{abi}'; expected 'C'") });
        }
        if library.trim().is_empty() || library.contains('\0') {
            return Err(CAbiSignatureError { message: "native library path must be non-empty and contain no NUL bytes".into() });
        }
        let mut chars = symbol.chars();
        let valid_start = chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic());
        if !valid_start || !chars.all(|c| c == '_' || c.is_ascii_alphanumeric()) {
            return Err(CAbiSignatureError { message: format!("invalid C function symbol '{symbol}'") });
        }
        let signature = CAbiSignature::new(parameters, result)?;
        Ok(Self { library: library.into(), symbol: symbol.into(), signature })
    }

    pub fn requires_unsafe(&self) -> bool {
        self.signature.requires_unsafe()
    }
}

#[cfg(test)]
mod declaration_tests {
    use super::CFunctionDeclaration;

    #[test]
    fn validates_external_c_function_metadata() {
        let decl = CFunctionDeclaration::new("C", "libm.so.6", "cos", &["CDouble"], "CDouble").unwrap();
        assert_eq!(decl.symbol, "cos");
        assert_eq!(decl.library, "libm.so.6");
        assert!(!decl.requires_unsafe());
        assert!(CFunctionDeclaration::new("Rust", "libm.so.6", "cos", &[], "CVoid").is_err());
        assert!(CFunctionDeclaration::new("C", "", "cos", &[], "CVoid").is_err());
        assert!(CFunctionDeclaration::new("C", "libm.so.6", "bad-symbol", &[], "CVoid").is_err());
    }
}
