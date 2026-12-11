//! Public Mosh interpreter runtime for embedding in native host applications.
//!
//! Device access is supplied by the host through `DeviceBackend`; the interpreter
//! itself does not assume that a platform or hardware resource is available.

pub mod ai;
pub mod android_backend;
pub mod builtins;
pub mod c_abi;
pub mod c_library;
pub mod device;
pub mod device_stream;
pub mod ffi;
pub mod interpreter;
pub mod jni_bridge;
pub mod layout;
pub mod lexer;
pub mod llvm_backend;
pub mod llvm_types;
pub mod module_registry;
pub mod ownership;
pub mod runtime;
pub mod string_abi;
pub mod parser;
pub mod semantic;
pub mod source_ownership;
pub mod typecheck;

pub use ai::{AiBackend, AiCapability, AiError, AiGenerationRequest, AiGenerationResponse, AiRegistry};
pub use interpreter::{Interpreter, RuntimeError, RuntimeErrorCode, Value};
