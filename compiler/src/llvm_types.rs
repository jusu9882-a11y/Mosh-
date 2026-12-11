//! Shared scalar type descriptions for the LLVM backend.
//!
//! The current emitter lowers integer and floating-point scalars. Bool and
//! String are described for ABI planning only; their presence here does not
//! imply source-level LLVM lowering or runtime ownership integration. The
//! current String aggregate spelling describes the 64-bit native ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeType {
    Int,
    Bool,
    Float,
    String,
}

impl NativeType {
    /// Resolve the built-in scalar spellings accepted by Mosh declarations.
    pub fn from_mosh_name(name: &str) -> Option<Self> {
        match name {
            "Int" | "i64" => Some(Self::Int),
            "Bool" | "bool" => Some(Self::Bool),
            "Float" | "f64" | "double" => Some(Self::Float),
            "String" | "str" => Some(Self::String),
            _ => None,
        }
    }

    /// LLVM value type used for this scalar in the native representation.
    pub fn llvm_value_type(self) -> &'static str {
        match self {
            Self::Int => "i64",
            Self::Bool => "i1",
            Self::Float => "double",
            // Matches RuntimeString and compiler/include/mosh_string.h:
            // data pointer, byte length, and allocation capacity.
            Self::String => "{ ptr, i64, i64 }",
        }
    }

    /// Required alignment for stack storage of this scalar.
    pub fn alignment(self) -> u8 {
        match self {
            Self::Int | Self::Float => 8,
            Self::Bool => 1,
            Self::String => 8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NativeType;

    #[test]
    fn resolves_mosh_scalar_type_aliases() {
        assert_eq!(NativeType::from_mosh_name("Int"), Some(NativeType::Int));
        assert_eq!(NativeType::from_mosh_name("i64"), Some(NativeType::Int));
        assert_eq!(NativeType::from_mosh_name("Bool"), Some(NativeType::Bool));
        assert_eq!(NativeType::from_mosh_name("bool"), Some(NativeType::Bool));
        assert_eq!(NativeType::from_mosh_name("Float"), Some(NativeType::Float));
        assert_eq!(NativeType::from_mosh_name("f64"), Some(NativeType::Float));
        assert_eq!(NativeType::from_mosh_name("double"), Some(NativeType::Float));
        assert_eq!(NativeType::from_mosh_name("String"), Some(NativeType::String));
        assert_eq!(NativeType::from_mosh_name("str"), Some(NativeType::String));
        assert_eq!(NativeType::from_mosh_name("Unknown"), None);
    }

    #[test]
    fn exposes_llvm_scalar_storage_types_and_alignments() {
        assert_eq!(NativeType::Int.llvm_value_type(), "i64");
        assert_eq!(NativeType::Bool.llvm_value_type(), "i1");
        assert_eq!(NativeType::Float.llvm_value_type(), "double");
        assert_eq!(NativeType::String.llvm_value_type(), "{ ptr, i64, i64 }");
        assert_eq!(NativeType::Int.alignment(), 8);
        assert_eq!(NativeType::Bool.alignment(), 1);
        assert_eq!(NativeType::Float.alignment(), 8);
        assert_eq!(NativeType::String.alignment(), 8);
    }
}
