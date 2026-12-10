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
}
