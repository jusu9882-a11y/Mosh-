//! Shared registry for built-in function names recognized by static analysis.
//!
//! Runtime implementations remain in the interpreter. Keeping name recognition here
//! prevents semantic analysis and type checking from drifting apart.

/// Returns whether a name is a built-in function available to Mosh source programs.
pub fn is_builtin(name: &str) -> bool {
    matches!(name,
        "print" |\n        "input" |\n        "len" |\n        "push" |\n        "pop" |\n        "keys" |\n        "has_key" |\n        "remove" |\n        "values" |\n        "sorted" |\n        "reverse" |\n        "upper" |\n        "lower" |\n        "trim" |\n        "trim_start" |\n        "trim_end" |\n        "contains" |\n        "starts_with" |\n        "ends_with" |\n        "replace" |\n        "split" |\n        "join" |\n        "read_text" |\n        "write_text" |\n        "append_text" |\n        "file_exists" |\n        "create_dir" |\n        "path_join" |\n        "current_dir" |\n        "absolute_path" |\n        "is_dir" |\n        "is_file" |\n        "file_size" |\n        "list_dir" |\n        "range" |\n        "sum" |\n        "sqrt" |\n        "pow" |\n        "min" |\n        "max" |\n        "round" |\n        "int" |\n        "type"
    )
}

#[cfg(test)]
mod tests {
    use super::is_builtin;
    #[test]
    fn recognizes_every_registered_builtin() {
        for name in ["print", "input", "len", "push", "pop", "keys", "has_key", "remove", "values", "sorted", "reverse", "upper", "lower", "trim", "trim_start", "trim_end", "contains", "starts_with", "ends_with", "replace", "split", "join", "read_text", "write_text", "append_text", "file_exists", "create_dir", "path_join", "current_dir", "absolute_path", "is_dir", "is_file", "file_size", "list_dir", "range", "sum", "sqrt", "pow", "min", "max", "round", "int", "type"] {
            assert!(is_builtin(name), "missing built-in: {name}");
        }
    }
    #[test]
    fn rejects_unknown_names() {
        for name in ["not_a_builtin", "device.camera.frame", "str", "abs"] {
            assert!(!is_builtin(name), "unexpected built-in: {name}");
        }
    }
}
