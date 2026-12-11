use crate::ai::{AiBackend, AiError, AiGenerationRequest, AiRegistry};
use crate::device::{DeviceRegistry, PermissionState};
use crate::device_stream::{LumaFrame, SensorReading};
use std::sync::{Arc, Mutex};
use crate::lexer::{Span, TokenKind};
use crate::parser::{Expr, Program, Stmt};
use crate::module_registry::ModuleRegistry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use std::fs;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

#[derive(Debug, Clone)]
pub enum Value {
    Integer(i64),
    Float(f64),
    String(String),
    Boolean(bool),
    List(Rc<RefCell<Vec<Value>>>),
    Dict(Rc<RefCell<HashMap<String, Value>>>),
    Tuple(Vec<Value>),
    /// Non-owning reference returned from a function. Weak ownership ensures
    /// a reference to a local cannot keep its dead stack binding alive.
    Reference(Weak<RefCell<Value>>, bool),
    Module(Rc<RefCell<Interpreter>>),
    FunctionRef(Rc<RefCell<Interpreter>>, String),
    DeviceRoot,
    DeviceModule(String),
    DeviceFunction(String, String),
    StdRoot,
    StdModule(String),
    StdFunction(String, String),
    NetRoot,
    NetModule(String),
    NetFunction(String, String),
    WebRoot,
    WebModule(String),
    WebFunction(String, String),
    AiRoot,
    AiModule(String),
    AiFunction(String, String),
    Nil,
}

/// Clone a value graph without retaining aliases to mutable collections in the
/// original graph. The memo preserves shared subgraphs and safely handles cycles.
fn deep_clone_value(value: &Value, seen: &mut HashMap<(u8, usize), Value>) -> Value {
    match value {
        Value::List(values) => {
            let key = (0, Rc::as_ptr(values) as usize);
            if let Some(cloned) = seen.get(&key) { return cloned.clone(); }
            let storage = Rc::new(RefCell::new(Vec::new()));
            let cloned = Value::List(storage.clone());
            seen.insert(key, cloned.clone());
            let items = values.borrow().iter()
                .map(|item| deep_clone_value(item, seen))
                .collect();
            *storage.borrow_mut() = items;
            cloned
        }
        Value::Dict(entries) => {
            let key = (1, Rc::as_ptr(entries) as usize);
            if let Some(cloned) = seen.get(&key) { return cloned.clone(); }
            let storage = Rc::new(RefCell::new(HashMap::new()));
            let cloned = Value::Dict(storage.clone());
            seen.insert(key, cloned.clone());
            let items = entries.borrow().iter()
                .map(|(name, item)| (name.clone(), deep_clone_value(item, seen)))
                .collect();
            *storage.borrow_mut() = items;
            cloned
        }
        Value::Tuple(items) => Value::Tuple(items.iter()
            .map(|item| deep_clone_value(item, seen))
            .collect()),
        _ => value.clone(),
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Boolean(a), Self::Boolean(b)) => a == b,
            (Self::List(a), Self::List(b)) => *a.borrow() == *b.borrow(),
            (Self::Dict(a), Self::Dict(b)) => *a.borrow() == *b.borrow(),
            (Self::Tuple(a), Self::Tuple(b)) => a == b,
            (Self::Reference(a, am), Self::Reference(b, bm)) => am == bm && Weak::ptr_eq(a, b),
            (Self::Module(a), Self::Module(b)) => Rc::ptr_eq(a, b),
            (Self::FunctionRef(a, an), Self::FunctionRef(b, bn)) => an == bn && Rc::ptr_eq(a, b),
            (Self::DeviceRoot, Self::DeviceRoot) => true,
            (Self::DeviceModule(a), Self::DeviceModule(b)) => a == b,
            (Self::DeviceFunction(am, an), Self::DeviceFunction(bm, bn)) => am == bm && an == bn,
            (Self::StdRoot, Self::StdRoot) => true,
            (Self::StdModule(a), Self::StdModule(b)) => a == b,
            (Self::StdFunction(am, an), Self::StdFunction(bm, bn)) => am == bm && an == bn,
            (Self::NetRoot, Self::NetRoot) | (Self::WebRoot, Self::WebRoot) | (Self::AiRoot, Self::AiRoot) => true,
            (Self::NetModule(a), Self::NetModule(b)) | (Self::WebModule(a), Self::WebModule(b)) | (Self::AiModule(a), Self::AiModule(b)) => a == b,
            (Self::NetFunction(am, an), Self::NetFunction(bm, bn))
            | (Self::WebFunction(am, an), Self::WebFunction(bm, bn))
            | (Self::AiFunction(am, an), Self::AiFunction(bm, bn)) => am == bm && an == bn,
            (Self::Nil, Self::Nil) => true,
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(v) => write!(f, "{v}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::String(v) => write!(f, "{v}"),
            Self::Boolean(v) => write!(f, "{v}"),
            Self::List(values) => {
                let values = values.borrow();
                write!(f, "[")?;
                for (index, value) in values.iter().enumerate() {
                    if index > 0 { write!(f, ", ")?; }
                    write!(f, "{value}")?;
                }
                write!(f, "]")
            }
            Self::Dict(entries) => {
                let entries = entries.borrow();
                let mut keys: Vec<_> = entries.keys().collect(); keys.sort();
                write!(f, "{{")?;
                for (index, key) in keys.iter().enumerate() { if index > 0 { write!(f, ", ")?; } write!(f, "\"{}\": {}", key, entries[*key])?; }
                write!(f, "}}")
            }
            Self::Tuple(values) => {
                write!(f, "(")?;
                for (index, value) in values.iter().enumerate() { if index > 0 { write!(f, ", ")?; } write!(f, "{value}")?; }
                if values.len() == 1 { write!(f, ",")?; }
                write!(f, ")")
            }
            Self::Reference(reference, _) => match reference.upgrade() {
                Some(value) => write!(f, "{}", value.borrow()),
                None => write!(f, "<dangling reference>"),
            },
            Self::Module(_) => write!(f, "<module>"),
            Self::FunctionRef(_, name) => write!(f, "<function {name}>"),
            Self::DeviceRoot => write!(f, "<device namespace>"),
            Self::DeviceModule(name) => write!(f, "<device module {name}>"),
            Self::DeviceFunction(module, name) => write!(f, "<device function {module}.{name}>"),
            Self::StdRoot => write!(f, "<std namespace>"),
            Self::StdModule(name) => write!(f, "<std module {name}>"),
            Self::StdFunction(module, name) => write!(f, "<std function {module}.{name}>"),
            Self::NetRoot => write!(f, "<net namespace>"),
            Self::NetModule(name) => write!(f, "<net module {name}>"),
            Self::NetFunction(module, name) => write!(f, "<net function {module}.{name}>"),
            Self::WebRoot => write!(f, "<web namespace>"),
            Self::WebModule(name) => write!(f, "<web module {name}>"),
            Self::WebFunction(module, name) => write!(f, "<web function {module}.{name}>"),
            Self::AiRoot => write!(f, "<ai namespace>"),
            Self::AiModule(name) => write!(f, "<ai module {name}>"),
            Self::AiFunction(module, name) => write!(f, "<ai function {module}.{name}>"),
            Self::Nil => write!(f, "nil"),
        }
    }
}

/// Stable machine-readable runtime error categories.
///
/// Keep the string representation stable for embedders while ensuring that
/// core operations select their category explicitly rather than by parsing
/// human-readable diagnostic text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeErrorCode {
    Runtime,
    MathDivisionByZero,
    MathOverflow,
    Json,
    Network,
    NetworkTimeout,
    HttpTlsUnavailable,
    AiUnavailable,
    AiInvalidRequest,
    AiProviderFailure,
}

impl RuntimeErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "RUNTIME_ERROR",
            Self::MathDivisionByZero => "MATH_DIVISION_BY_ZERO",
            Self::MathOverflow => "MATH_OVERFLOW",
            Self::Json => "JSON_ERROR",
            Self::Network => "NETWORK_ERROR",
            Self::NetworkTimeout => "NETWORK_TIMEOUT",
            Self::HttpTlsUnavailable => "HTTP_TLS_UNAVAILABLE",
            Self::AiUnavailable => "AI_UNAVAILABLE",
            Self::AiInvalidRequest => "AI_INVALID_REQUEST",
            Self::AiProviderFailure => "AI_PROVIDER_FAILURE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeError {
    pub message: String,
    pub code: String,
    pub span: Span,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {} at {}:{}", self.code, self.message, self.span.line, self.span.column)
    }
}
impl std::error::Error for RuntimeError {}

#[derive(Debug, Clone)]
struct Binding {
    value: Rc<RefCell<Value>>,
    mutable: bool,
    read_only_reference: bool,
}

fn runtime_expr_span(expr: &Expr) -> Span {
    match expr {
        Expr::Identifier { span, .. }
        | Expr::Integer { span, .. }
        | Expr::Float { span, .. }
        | Expr::String { span, .. }
        | Expr::Boolean { span, .. }
        | Expr::List { span, .. }
        | Expr::Dict { span, .. }
        | Expr::Tuple { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Binary { span, .. }
        | Expr::Call { span, .. }
        | Expr::Member { span, .. }
        | Expr::Index { span, .. } => *span,
    }
}

enum RuntimeArgument {
    Value(Value),
    SharedReference(Rc<RefCell<Value>>),
    MutableReference(Rc<RefCell<Value>>),
}

#[derive(Debug, Clone)]
struct Function {
    params: Vec<crate::parser::Parameter>,
    return_type: Option<crate::parser::TypeExpr>,
    body: Vec<Stmt>,
}

enum Flow {
    Continue,
    Return(Value),
}

#[derive(Debug)]
pub struct Interpreter {
    scopes: Vec<HashMap<String, Binding>>,
    functions: HashMap<String, Function>,
    c_functions: HashMap<String, crate::c_abi::CFunctionDeclaration>,
    return_reference_scopes: Vec<bool>,
    return_mutable_reference_scopes: Vec<bool>,
    output: bool,
    source_path: Option<PathBuf>,
    module_cache: Rc<RefCell<HashMap<PathBuf, Rc<RefCell<Interpreter>>>>>,
    import_stack: Rc<RefCell<Vec<PathBuf>>>,
    device_registry: DeviceRegistry,
    module_registry: ModuleRegistry,
    ai_registry: AiRegistry,
    camera_frame: Arc<Mutex<Option<LumaFrame>>>,
    sensor_event: Arc<Mutex<Option<SensorReading>>>,
    /// Filesystem capability root used by std.files; paths are always relative to this directory.
    fs_root: PathBuf,
}


fn runtime_type_name(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "Int",
        Value::Float(_) => "Float",
        Value::Boolean(_) => "Bool",
        Value::String(_) => "String",
        Value::List(_) => "List",
        Value::Dict(_) => "Dict",
        Value::Tuple(_) => "Tuple",
        Value::Reference(_, _) => "Reference",
        Value::Nil => "Unit",
        Value::Module(_) => "Module",
        Value::FunctionRef(_, _) | Value::DeviceFunction(_, _) | Value::StdFunction(_, _) | Value::NetFunction(_, _) | Value::WebFunction(_, _) | Value::AiFunction(_, _) => "Function",
        Value::DeviceRoot | Value::StdRoot | Value::NetRoot | Value::WebRoot | Value::AiRoot => "Namespace",
        Value::DeviceModule(_) | Value::StdModule(_) | Value::NetModule(_) | Value::WebModule(_) | Value::AiModule(_) => "Module",
    }
}

fn runtime_type_matches(value: &Value, expected: &str) -> bool {
    let expected = expected.trim();
    if let Some(inner) = expected.strip_prefix("&mut ") {
        return matches!(value, Value::Reference(_, true)) && match value {
            Value::Reference(reference, _) => reference.upgrade().is_some_and(|cell| runtime_type_matches(&cell.borrow(), inner)),
            _ => false,
        };
    }
    if let Some(inner) = expected.strip_prefix('&') {
        return matches!(value, Value::Reference(_, _)) && match value {
            Value::Reference(reference, _) => reference.upgrade().is_some_and(|cell| runtime_type_matches(&cell.borrow(), inner)),
            _ => false,
        };
    }
    if let Some(inner) = expected.strip_prefix("List<").and_then(|s| s.strip_suffix('>')) {
        return match value {
            Value::List(values) => values.borrow().iter().all(|item| runtime_type_matches(item, inner)),
            _ => false,
        };
    }
    if let Some(inner) = expected.strip_prefix("Dict<String,").and_then(|s| s.strip_suffix('>')) {
        let inner = inner.trim();
        return match value {
            Value::Dict(entries) => entries.borrow().values().all(|item| runtime_type_matches(item, inner)),
            _ => false,
        };
    }
    match expected {
        "Int" => matches!(value, Value::Integer(_)),
        "Float" => matches!(value, Value::Float(_) | Value::Integer(_)),
        "Bool" => matches!(value, Value::Boolean(_)),
        "String" => matches!(value, Value::String(_)),
        "List" => matches!(value, Value::List(_)),
        "Dict" => matches!(value, Value::Dict(_)),
        "Tuple" => matches!(value, Value::Tuple(_)),
        "Unit" => matches!(value, Value::Nil),
        _ => true,
    }
}

impl Interpreter {
    pub fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            functions: HashMap::new(),
            c_functions: HashMap::new(),
            return_reference_scopes: Vec::new(),
            return_mutable_reference_scopes: Vec::new(),
            output: false,
            source_path: None,
            module_cache: Rc::new(RefCell::new(HashMap::new())),
            import_stack: Rc::new(RefCell::new(Vec::new())),
            device_registry: DeviceRegistry::system_default(),
            module_registry: ModuleRegistry::new(),
            ai_registry: AiRegistry::unsupported(),
            camera_frame: Arc::new(Mutex::new(None)),
            sensor_event: Arc::new(Mutex::new(None)),
            fs_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }

    /// Create an interpreter whose std.files operations are confined to `root`.
    pub fn with_fs_root(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref().canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "filesystem root must be a directory"));
        }
        let mut interpreter = Self::new();
        interpreter.fs_root = root;
        Ok(interpreter)
    }

    pub fn with_device_backend(backend: std::sync::Arc<dyn crate::device::DeviceBackend>) -> Self {
        let mut interpreter = Self::new();
        interpreter.device_registry = DeviceRegistry::new(backend);
        interpreter
    }

    pub fn with_ai_backend(backend: std::sync::Arc<dyn AiBackend>) -> Self {
        let mut interpreter = Self::new();
        interpreter.ai_registry = AiRegistry::new(backend);
        interpreter
    }

    fn with_module_state(cache: Rc<RefCell<HashMap<PathBuf, Rc<RefCell<Interpreter>>>>>, stack: Rc<RefCell<Vec<PathBuf>>>, source_path: PathBuf, device_registry: DeviceRegistry, module_registry: ModuleRegistry, ai_registry: AiRegistry, camera_frame: Arc<Mutex<Option<LumaFrame>>>, sensor_event: Arc<Mutex<Option<SensorReading>>>, fs_root: PathBuf) -> Self {
        Self { scopes: vec![HashMap::new()], functions: HashMap::new(), c_functions: HashMap::new(), return_reference_scopes: Vec::new(), return_mutable_reference_scopes: Vec::new(), output: false, source_path: Some(source_path), module_cache: cache, import_stack: stack, device_registry, module_registry, ai_registry, camera_frame, sensor_event, fs_root }
    }

    /// Register a native function for calls from ordinary Mosh expressions.
    ///
    /// # Safety
    /// The trusted library and symbol must implement the exact declared C ABI.
    pub unsafe fn register_c_function(
        &mut self,
        name: &str,
        declaration: crate::c_abi::CFunctionDeclaration,
    ) -> Result<(), String> {
        if name.is_empty() || !name.chars().enumerate().all(|(i, ch)| {
            if i == 0 { ch == '_' || ch.is_ascii_alphabetic() }
            else { ch == '_' || ch.is_ascii_alphanumeric() }
        }) {
            return Err("Mosh C function binding name must be a valid identifier".into());
        }
        match (declaration.signature.parameters.as_slice(), declaration.signature.result) {
            ([crate::c_abi::CAbiType::Int], crate::c_abi::CAbiType::Int)
            | ([crate::c_abi::CAbiType::Double], crate::c_abi::CAbiType::Double)
            | ([crate::c_abi::CAbiType::Double, crate::c_abi::CAbiType::Double], crate::c_abi::CAbiType::Double) => {}
            _ => return Err("registered Mosh C functions currently support only CInt -> CInt and CDouble -> CDouble".into()),
        }
        if self.c_functions.contains_key(name) || self.functions.contains_key(name) {
            return Err(format!("function '{name}' is already registered"));
        }
        self.c_functions.insert(name.to_owned(), declaration);
        Ok(())
    }

    /// Register every validated top-level extern C declaration returned by
    /// parser::parse_with_extern_c. The source-level function name is the C
    /// symbol name; each declaration is still subject to the interpreter's
    /// supported-signature checks and explicit unsafe host trust boundary.
    ///
    /// # Safety
    /// Every declared native library and symbol must implement its declared C ABI.
    pub unsafe fn register_extern_c_declarations(
        &mut self,
        declarations: &[crate::c_abi::CFunctionDeclaration],
    ) -> Result<(), String> {
        for declaration in declarations {
            let binding = declaration.symbol.clone();
            self.register_c_function(&binding, declaration.clone())?;
        }
        Ok(())
    }

    pub fn set_camera_frame(&mut self, frame: Option<LumaFrame>) {
        *self.camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = frame;
    }

    pub fn set_sensor_event(&mut self, event: Option<SensorReading>) {
        *self.sensor_event.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = event;
    }

    /// Invoke a previously validated C declaration from the embedding host.
    ///
    /// This host API currently supports one-argument CInt -> CInt and
    /// CDouble -> CDouble functions. It deliberately does not expose raw
    /// pointers, aggregates, variadics, or callbacks to interpreted code.
    ///
    /// # Safety
    /// The declared library and symbol must implement the exact C ABI signature.
    pub unsafe fn invoke_c_function(
        &self,
        declaration: &crate::c_abi::CFunctionDeclaration,
        arguments: &[Value],
    ) -> Result<Value, String> {
        use crate::c_abi::CAbiType;
        let library = unsafe { crate::c_library::CLibrary::open(&declaration.library)? };
        match (declaration.signature.parameters.as_slice(), declaration.signature.result, arguments) {
            ([CAbiType::Int], CAbiType::Int, [Value::Integer(value)]) => {
                let value = i32::try_from(*value).map_err(|_| "CInt argument is outside the 32-bit signed range".to_string())?;
                let result = unsafe { library.call_declared_i32_1(declaration, value)? };
                Ok(Value::Integer(result as i64))
            }
            ([CAbiType::Double], CAbiType::Double, [Value::Float(value)]) => {
                if !value.is_finite() { return Err("non-finite floating-point arguments are not accepted by the C bridge".into()); }
                let result = unsafe { library.call_declared_f64_1(declaration, *value)? };
                if !result.is_finite() { return Err("C function returned a non-finite floating-point value".into()); }
                Ok(Value::Float(result))
            }
            ([CAbiType::Double], CAbiType::Double, [Value::Integer(value)]) => {
                let result = unsafe { library.call_declared_f64_1(declaration, *value as f64)? };
                if !result.is_finite() { return Err("C function returned a non-finite floating-point value".into()); }
                Ok(Value::Float(result))
            }
            ([CAbiType::Double, CAbiType::Double], CAbiType::Double, [a, b]) => {
                let number = |value: &Value| match value {
                    Value::Float(v) if v.is_finite() => Ok(*v),
                    Value::Integer(v) => Ok(*v as f64),
                    Value::Float(_) => Err("non-finite floating-point arguments are not accepted by the C bridge".to_string()),
                    _ => Err("two-argument CDouble calls require numeric Mosh arguments".to_string()),
                };
                let a = number(a)?;
                let b = number(b)?;
                let result = unsafe { library.call_declared_f64_2(declaration, a, b)? };
                if !result.is_finite() { return Err("C function returned a non-finite floating-point value".into()); }
                Ok(Value::Float(result))
            }
            _ => Err("C declaration signature or argument values are incompatible with the supported interpreter bridge".into()),
        }
    }

    pub fn set_source_path(&mut self, path: impl AsRef<Path>) {
        self.source_path = Some(path.as_ref().to_path_buf());
    }

    pub fn set_echo(&mut self, enabled: bool) {
        self.output = enabled;
    }

    pub fn execute(&mut self, program: &Program) -> Result<Value, RuntimeError> {
        if !self.c_functions.is_empty() {
            let bindings = self.c_functions.iter()
                .map(|(name, declaration)| (name.clone(), declaration.clone()))
                .collect::<Vec<_>>();
            if let Err(errors) = crate::typecheck::check_with_c_functions(program, &bindings) {
                if let Some(error) = errors.first() {
                    return Err(self.error(
                        &format!("native function type check failed: {}", error.message),
                        error.span,
                    ));
                }
            }
        }
        let mut last = Value::Nil;
        for statement in &program.statements {
            if let Stmt::Expression { expression, .. } = statement {
                last = self.eval(expression)?;
                if self.output { println!("{last}"); }
                continue;
            }
            match self.execute_stmt(statement)? {
                Flow::Continue => {}
                Flow::Return(_) => return Err(self.error("return used outside a function", stmt_span(statement))),
            }
        }
        Ok(last)
    }

    fn load_module(&mut self, requested: &str, span: Span) -> Result<Rc<RefCell<Interpreter>>, RuntimeError> {
        let requested_path = Path::new(requested);
        if requested_path.is_absolute() {
            return Err(self.error("absolute module imports are not allowed inside the filesystem sandbox", span));
        }
        let base = self.source_path.as_ref().and_then(|p| p.parent()).ok_or_else(|| self.error(
            "relative imports require execution from a .mosh file; imports are unavailable in the REPL", span))?;
        let candidate = base.join(requested_path);
        let canonical = candidate.canonicalize().map_err(|error| self.error(
            &format!("cannot resolve imported module '{}': {error}", candidate.display()), span))?;
        if !canonical.starts_with(&self.fs_root) {
            return Err(self.error("imported module resolves outside the filesystem sandbox", span));
        }
        if let Some(module) = self.module_cache.borrow().get(&canonical).cloned() { return Ok(module); }
        {
            let stack = self.import_stack.borrow();
            if let Some(position) = stack.iter().position(|path| path == &canonical) {
                let mut chain = stack[position..].iter().map(|p| p.display().to_string()).collect::<Vec<_>>();
                chain.push(canonical.display().to_string());
                return Err(self.error(&format!("circular import detected: {}", chain.join(" -> ")), span));
            }
        }
        let relative = canonical.strip_prefix(&self.fs_root).map_err(|_| self.error(
            "imported module resolves outside the filesystem sandbox", span))?;
        let sandbox = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority()).map_err(|error| self.error(
            &format!("cannot open filesystem sandbox: {error}"), span))?;
        let source = sandbox.read_to_string(relative).map_err(|error| self.error(
            &format!("cannot read imported module '{}': {error}", canonical.display()), span))?;
        let tokens = crate::lexer::tokenize(&source).map_err(|error| self.error(
            &format!("{}: {error}", canonical.display()), span))?;
        let program = crate::parser::parse(&tokens).map_err(|error| self.error(
            &format!("{}: {error}", canonical.display()), span))?;
        self.import_stack.borrow_mut().push(canonical.clone());
        let module = Rc::new(RefCell::new(Interpreter::with_module_state(
            self.module_cache.clone(), self.import_stack.clone(), canonical.clone(), self.device_registry.clone(), self.module_registry.clone(), self.ai_registry.clone(), self.camera_frame.clone(), self.sensor_event.clone(), self.fs_root.clone())));
        let execution = module.borrow_mut().execute(&program);
        self.import_stack.borrow_mut().pop();
        execution.map_err(|error| self.error(
            &format!("module '{}' failed: {error}", canonical.display()), span))?;
        self.module_cache.borrow_mut().insert(canonical, module.clone());
        Ok(module)
    }

    fn current_function_returns_reference(&self) -> bool {
        self.return_reference_scopes.last().copied().unwrap_or(false)
    }

    fn current_function_returns_mutable_reference(&self) -> bool {
        self.return_mutable_reference_scopes.last().copied().unwrap_or(false)
    }

    fn execute_block(&mut self, statements: &[Stmt], scoped: bool) -> Result<Flow, RuntimeError> {
        if scoped { self.scopes.push(HashMap::new()); }
        let result = (|| {
            for statement in statements {
                match self.execute_stmt(statement)? {
                    Flow::Continue => {}
                    flow @ Flow::Return(_) => return Ok(flow),
                }
            }
            Ok(Flow::Continue)
        })();
        if scoped { self.scopes.pop(); }
        result
    }

    fn execute_stmt(&mut self, stmt: &Stmt) -> Result<Flow, RuntimeError> {
        match stmt {
            Stmt::Import { path, alias, span } => {
                let module = self.load_module(path, *span)?;
                if self.scopes.last().is_some_and(|scope| scope.contains_key(alias)) { return Err(self.error(&format!("'{alias}' is already declared in this scope"), *span)); }
                self.scopes.last_mut().expect("interpreter always has a scope").insert(alias.clone(), Binding { value: Rc::new(RefCell::new(Value::Module(module))), mutable: false, read_only_reference: false });
                Ok(Flow::Continue)
            }
            Stmt::Function { name, params, return_type, body, .. } => {
                self.functions.insert(name.clone(), Function {
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: body.clone(),
                });
                Ok(Flow::Continue)
            }
            Stmt::Let { name, mutable, value, span, .. } => {
                let value = match value {
                    Some(expr) => {
                        let derived_from_shared = self.expression_contains_shared_collection_source(expr);
                        let value = self.eval(expr)?;
                        if Self::contains_reference_value(&value) {
                            return Err(self.error("cannot store a reference or an aggregate containing references", *span));
                        }
                        if derived_from_shared && Self::contains_mutable_collection(&value) {
                            return Err(self.error("cannot store a collection derived from a shared reference; this would let mutable data escape its read-only borrow", *span));
                        }
                        value
                    }
                    None => Value::Nil,
                };
                let scope = self.scopes.last_mut().expect("interpreter always has a scope");
                if scope.contains_key(name) {
                    return Err(RuntimeError { message: format!("'{name}' is already declared in this scope"), code: "NAME_ALREADY_DECLARED".into(), span: *span });
                }
                scope.insert(name.clone(), Binding { value: Rc::new(RefCell::new(value)), mutable: *mutable, read_only_reference: false });
                Ok(Flow::Continue)
            }
            Stmt::Assign { target, value, span } => {
                let derived_from_shared = self.expression_contains_shared_collection_source(value);
                let next = self.eval(value)?;
                if Self::contains_reference_value(&next) {
                    return Err(self.error("cannot store a reference or an aggregate containing references", *span));
                }
                if derived_from_shared && Self::contains_mutable_collection(&next) {
                    return Err(self.error("cannot store a collection derived from a shared reference; this would let mutable data escape its read-only borrow", *span));
                }
                match target {
                    Expr::Identifier { name, .. } => {
                        for scope in self.scopes.iter_mut().rev() {
                            if let Some(binding) = scope.get_mut(name) {
                                if binding.read_only_reference {
                                    return Err(RuntimeError { message: format!("cannot reassign shared reference parameter '{name}'"), code: "SHARED_REFERENCE_REASSIGNMENT".into(), span: *span });
                                }
                                if !binding.mutable {
                                    return Err(RuntimeError { message: format!("cannot assign to immutable variable '{name}'; declare it with 'mut'"), code: "IMMUTABLE_ASSIGNMENT".into(), span: *span });
                                }
                                *binding.value.borrow_mut() = next;
                                return Ok(Flow::Continue);
                            }
                        }
                        Err(self.error(&format!("undefined variable '{name}'"), *span))
                    }
                    Expr::Index { object, index, .. } => {
                        self.ensure_writable_place(object, *span)?;
                        let object = self.eval(object)?;
                        let index = self.eval(index)?;
                        match object {
                            Value::List(values) => { let index = self.normalize_index(&index, values.borrow().len(), *span)?; values.borrow_mut()[index] = next; }
                            Value::Dict(entries) => { let Value::String(key) = index else { return Err(self.error("dictionary key must be a string", *span)); }; entries.borrow_mut().insert(key, next); }
                            _ => return Err(self.error("indexed assignment requires a list or dictionary", *span)),
                        }
                        Ok(Flow::Continue)
                    }
                    _ => Err(self.error("assignment target must be a variable or list index", *span)),
                }
            }
            Stmt::Expression { expression, .. } => {
                self.eval(expression)?;
                Ok(Flow::Continue)
            }
            Stmt::If { condition, then_body, else_body, span } => {
                let condition_value = self.eval(condition)?;
                if self.truthy(&condition_value) {
                    self.execute_block(then_body, true)
                } else if let Some(body) = else_body {
                    self.execute_block(body, true)
                } else {
                    let _ = span;
                    Ok(Flow::Continue)
                }
            }
            Stmt::While { condition, body, span } => {
                let mut iterations = 0usize;
                loop {
                    let condition_value = self.eval(condition)?;
                    if !self.truthy(&condition_value) { break; }
                    iterations += 1;
                    if iterations > 1_000_000 {
                        return Err(self.error("loop iteration safety limit exceeded (1,000,000)", *span));
                    }
                    if let flow @ Flow::Return(_) = self.execute_block(body, true)? { return Ok(flow); }
                }
                Ok(Flow::Continue)
            }
            Stmt::Raise { value, span } => {
                let raised = self.eval(value)?;
                Err(self.error(&raised.to_string(), *span))
            }
            Stmt::Try { body, catch_name, catch_body, .. } => {
                match self.execute_block(body, true) {
                    Ok(flow) => Ok(flow),
                    Err(error) => {
                        self.scopes.push(HashMap::new());
                        self.scopes.last_mut().unwrap().insert(
                            catch_name.clone(),
                            Binding { value: Rc::new(RefCell::new(Value::String(error.to_string()))), mutable: false, read_only_reference: false },
                        );
                        let result = self.execute_block(catch_body, true);
                        self.scopes.pop();
                        result
                    }
                }
            }
            Stmt::Return { value, span } => {
                let result = match value {
                    Some(expr) => {
                        let derived_from_shared = self.expression_contains_shared_collection_source(expr);
                        if let Expr::Identifier { name, .. } = expr {
                            if let Some(binding) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
                                // A reference-returning function returns a weak handle to
                                // the parameter's original cell, never a copied value.
                                if self.current_function_returns_reference() {
                                    return Ok(Flow::Return(Value::Reference(
                                        Rc::downgrade(&binding.value),
                                        self.current_function_returns_mutable_reference() && !binding.read_only_reference && binding.mutable,
                                    )));
                                }
                            }
                        }
                        if let Expr::Unary { operator, operand, .. } = expr {
                            if matches!(operator, TokenKind::Ampersand | TokenKind::Mut) {
                                if let Expr::Identifier { name, .. } = operand.as_ref() {
                                    if let Some(binding) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
                                        return Ok(Flow::Return(Value::Reference(
                                            Rc::downgrade(&binding.value),
                                            self.current_function_returns_mutable_reference() && *operator == TokenKind::Mut,
                                        )));
                                    }
                                }
                            }
                        }
                        let result = self.eval(expr)?;
                        if Self::contains_reference_value(&result) && !matches!(result, Value::Reference(_, _)) {
                            return Err(self.error("references cannot escape inside aggregates", *span));
                        }
                        if derived_from_shared && Self::contains_mutable_collection(&result) {
                            return Err(self.error("cannot return a collection derived from a shared reference; this would let mutable data escape its read-only borrow", *span));
                        }
                        result
                    }
                    None => Value::Nil,
                };
                Ok(Flow::Return(result))
            },
            Stmt::For { name, iterable, body, span } => {
                let derived_from_shared = self.expression_contains_shared_collection_source(iterable);
                let values: Vec<Value> = match self.eval(iterable)? {
                    Value::List(values) => {
                        let mut seen = HashMap::new();
                        values.borrow().iter().map(|value| deep_clone_value(value, &mut seen)).collect()
                    }
                    Value::String(value) => value.chars().map(|ch| Value::String(ch.to_string())).collect(),
                    Value::Tuple(values) => {
                        let mut seen = HashMap::new();
                        values.iter().map(|value| deep_clone_value(value, &mut seen)).collect()
                    }
                    Value::Dict(entries) => { let mut keys: Vec<_> = entries.borrow().keys().cloned().collect(); keys.sort(); keys.into_iter().map(Value::String).collect() }
                    _ => return Err(self.error("for-loop requires a list, dictionary, or string", *span)),
                };
                if derived_from_shared && values.iter().any(Self::contains_mutable_collection) {
                    return Err(self.error("cannot iterate mutable nested collections through a shared reference; extracting an element would let mutable data escape its read-only borrow", *span));
                }
                if values.len() > 1_000_000 {
                    return Err(self.error("for-loop iteration safety limit exceeded (1,000,000)", *span));
                }
                for value in values {
                    self.scopes.push(HashMap::new());
                    self.scopes.last_mut().unwrap().insert(name.clone(), Binding { value: Rc::new(RefCell::new(value)), mutable: false, read_only_reference: false });
                    let result = self.execute_block(body, true);
                    self.scopes.pop();
                    if let flow @ Flow::Return(_) = result? { return Ok(flow); }
                }
                Ok(Flow::Continue)
            },
        }
    }

    fn plain_call_values(arguments: Vec<RuntimeArgument>, span: Span, interpreter: &Self) -> Result<Vec<Value>, RuntimeError> {
        arguments.into_iter().map(|argument| match argument {
            RuntimeArgument::Value(value) => Ok(value),
            RuntimeArgument::SharedReference(_) | RuntimeArgument::MutableReference(_) => Err(interpreter.error("device and standard-library functions do not accept explicit reference arguments", span)),
        }).collect()
    }

    fn ensure_writable_place(&self, expr: &Expr, span: Span) -> Result<(), RuntimeError> {
        let root = match expr {
            Expr::Identifier { name, .. } => Some(name.as_str()),
            Expr::Index { object, .. } | Expr::Member { object, .. } => {
                return self.ensure_writable_place(object, span);
            }
            _ => None,
        };
        if let Some(name) = root {
            for scope in self.scopes.iter().rev() {
                if let Some(binding) = scope.get(name) {
                    if binding.read_only_reference {
                        return Err(self.error(
                            &format!("cannot mutate '{name}' through a shared reference; use '&mut'"),
                            span,
                        ));
                    }
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn contains_reference_value(value: &Value) -> bool {
        match value {
            Value::Reference(_, _) => true,
            Value::List(values) => values.borrow().iter().any(Self::contains_reference_value),
            Value::Dict(values) => values.borrow().values().any(Self::contains_reference_value),
            Value::Tuple(values) => values.iter().any(Self::contains_reference_value),
            _ => false,
        }
    }

    fn contains_mutable_collection(value: &Value) -> bool {
        match value {
            Value::List(_) | Value::Dict(_) => true,
            Value::Tuple(values) => values.iter().any(Self::contains_mutable_collection),
            _ => false,
        }
    }

    fn expression_contains_shared_collection_source(&self, expr: &Expr) -> bool {
        if self.read_only_root(expr).is_some() { return true; }
        match expr {
            Expr::List { elements, .. } | Expr::Tuple { elements, .. } =>
                elements.iter().any(|item| self.expression_contains_shared_collection_source(item)),
            Expr::Dict { entries, .. } => entries.iter().any(|(key, value)|
                self.expression_contains_shared_collection_source(key) || self.expression_contains_shared_collection_source(value)),
            Expr::Unary { operand, .. } | Expr::Member { object: operand, .. } =>
                self.expression_contains_shared_collection_source(operand),
            Expr::Binary { left, right, .. } =>
                self.expression_contains_shared_collection_source(left) || self.expression_contains_shared_collection_source(right),
            Expr::Call { arguments, .. } =>
                arguments.iter().any(|argument| self.expression_contains_shared_collection_source(argument)),
            Expr::Index { object, index, .. } =>
                self.expression_contains_shared_collection_source(object) || self.expression_contains_shared_collection_source(index),
            _ => false,
        }
    }

    fn read_only_root<'a>(&self, expr: &'a Expr) -> Option<&'a str> {
        match expr {
            Expr::Identifier { name, .. } => self.scopes.iter().rev()
                .find_map(|scope| scope.get(name).filter(|binding| binding.read_only_reference).map(|_| name.as_str())),
            Expr::Index { object, .. } | Expr::Member { object, .. } => self.read_only_root(object),
            _ => None,
        }
    }

    fn eval_call_argument(&mut self, expr: &Expr) -> Result<RuntimeArgument, RuntimeError> {
        if let Expr::Unary { operator, operand, span } = expr {
            if *operator == TokenKind::Ampersand || *operator == TokenKind::Mut {
                let Expr::Identifier { name, .. } = operand.as_ref() else {
                    return Err(self.error("references currently require a named variable", *span));
                };
                for scope in self.scopes.iter().rev() {
                    if let Some(binding) = scope.get(name) {
                        if *operator == TokenKind::Mut && binding.read_only_reference {
                            return Err(self.error(&format!("cannot upgrade shared reference '{name}' to a mutable reference"), *span));
                        }
                        if *operator == TokenKind::Mut && !binding.mutable {
                            return Err(self.error(&format!("cannot mutably borrow immutable variable '{name}'"), *span));
                        }
                        return if *operator == TokenKind::Mut {
                            Ok(RuntimeArgument::MutableReference(binding.value.clone()))
                        } else {
                            Ok(RuntimeArgument::SharedReference(binding.value.clone()))
                        };
                    }
                }
                return Err(self.error(&format!("undefined variable '{name}'"), *span));
            }
        }
        if let Expr::Identifier { name, .. } = expr {
            for scope in self.scopes.iter().rev() {
                if let Some(binding) = scope.get(name) {
                    if binding.read_only_reference {
                        return Ok(RuntimeArgument::SharedReference(binding.value.clone()));
                    }
                    break;
                }
            }
        }
        let value = self.eval(expr)?;
        if let Value::Reference(reference, mutable) = value {
            let cell = reference.upgrade().ok_or_else(|| self.error("returned reference origin is no longer alive", runtime_expr_span(expr)))?;
            return if mutable {
                Ok(RuntimeArgument::MutableReference(cell))
            } else {
                Ok(RuntimeArgument::SharedReference(cell))
            };
        }
        if self.read_only_root(expr).is_some() && matches!(value, Value::List(_) | Value::Dict(_)) {
            return Err(self.error("cannot pass a nested collection derived from a shared reference; this could let the collection escape its read-only borrow", runtime_expr_span(expr)));
        }
        Ok(RuntimeArgument::Value(value))
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, RuntimeError> {
        match expr {
            Expr::Integer { value, span } => value.parse::<i64>()
                .map(Value::Integer).map_err(|_| self.error("integer literal is out of range", *span)),
            Expr::Float { value, span } => value.parse::<f64>()
                .map(Value::Float).map_err(|_| self.error("invalid floating-point literal", *span)),
            Expr::String { value, span } => decode_string(value)
                .map(Value::String).ok_or_else(|| self.error("invalid string literal", *span)),
            Expr::Boolean { value, .. } => Ok(Value::Boolean(*value)),
            Expr::List { elements, .. } => {
                let values = elements.iter().map(|element| self.eval(element)).collect::<Result<Vec<_>, _>>()?;
                Ok(Value::List(Rc::new(RefCell::new(values))))
            }
            Expr::Dict { entries, span } => {
                let mut values = HashMap::new();
                for (key, value) in entries {
                    let Expr::String { value: raw_key, .. } = key else { return Err(self.error("dictionary keys must be strings", *span)); };
                    let key = decode_string(raw_key).ok_or_else(|| self.error("invalid dictionary key", *span))?;
                    values.insert(key, self.eval(value)?);
                }
                Ok(Value::Dict(Rc::new(RefCell::new(values))))
            }
            Expr::Tuple { elements, .. } => {
                let values = elements.iter().map(|element| self.eval(element)).collect::<Result<Vec<_>, _>>()?;
                Ok(Value::Tuple(values))
            }
            Expr::Identifier { name, span } => {
                for scope in self.scopes.iter().rev() {
                    if let Some(binding) = scope.get(name) { return Ok(binding.value.borrow().clone()); }
                }
                if name == "device" { Ok(Value::DeviceRoot) } else if name == "std" { Ok(Value::StdRoot) } else if name == "net" { Ok(Value::NetRoot) } else if name == "web" { Ok(Value::WebRoot) } else if name == "ai" { Ok(Value::AiRoot) } else { Err(self.error(&format!("undefined variable '{name}'"), *span)) }
            }
            Expr::Unary { operator, operand, span } => {
                let value = self.eval(operand)?;
                match (operator, value) {
                    (TokenKind::Minus, Value::Integer(v)) => v.checked_neg().map(Value::Integer).ok_or_else(|| self.error("integer overflow", *span)),
                    (TokenKind::Minus, Value::Float(v)) => Ok(Value::Float(-v)),
                    (TokenKind::Bang, v) => Ok(Value::Boolean(!self.truthy(&v))),
                    _ => Err(self.error("unsupported unary operation", *span)),
                }
            }
            Expr::Binary { left, operator, right, span } => {
                let lhs = self.eval(left)?;
                if *operator == TokenKind::Ampersand && !self.truthy(&lhs) { return Ok(Value::Boolean(false)); }
                if *operator == TokenKind::Pipe && self.truthy(&lhs) { return Ok(Value::Boolean(true)); }
                let rhs = self.eval(right)?;
                self.binary(lhs, operator, rhs, *span)
            }
            Expr::Call { callee, arguments, span } => {
                if let Expr::Identifier { name, .. } = callee.as_ref() {
                    if matches!(name.as_str(), "push" | "pop" | "remove") {
                        if let Some(target) = arguments.first() { self.ensure_writable_place(target, *span)?; }
                    }
                }
                let args = arguments.iter().map(|arg| self.eval_call_argument(arg)).collect::<Result<Vec<_>, _>>()?;
                match callee.as_ref() {
                    Expr::Identifier { name, .. } => self.call(name, args, *span),
                    _ => match self.eval(callee)? {
                        Value::FunctionRef(module, name) => module.borrow_mut().call(&name, args, *span),
                        Value::DeviceFunction(module, name) => {
                            let values = Self::plain_call_values(args, *span, self)?;
                            self.call_device(&module, &name, values, *span)
                        },
                        Value::StdFunction(module, name) => {
                            let values = Self::plain_call_values(args, *span, self)?;
                            self.call_std(&module, &name, values, *span)
                        },
                        Value::NetFunction(module, name) => {
                            let values = Self::plain_call_values(args, *span, self)?;
                            self.call_net(&module, &name, values, *span)
                        },
                        Value::WebFunction(module, name) => {
                            let values = Self::plain_call_values(args, *span, self)?;
                            self.call_web(&module, &name, values, *span)
                        },
                        Value::AiFunction(module, name) => {
                            let values = Self::plain_call_values(args, *span, self)?;
                            self.call_ai(&module, &name, values, *span)
                        },
                        _ => Err(self.error("expression is not callable", *span)),
                    }
                }
            }
            Expr::Index { object, index, span } => {
                let object = self.eval(object)?;
                let index = self.eval(index)?;
                match object {
                    Value::List(values) => { let index = self.normalize_index(&index, values.borrow().len(), *span)?; Ok(values.borrow()[index].clone()) }
                    Value::Dict(entries) => { let Value::String(key) = index else { return Err(self.error("dictionary key must be a string", *span)); }; entries.borrow().get(&key).cloned().ok_or_else(|| self.error(&format!("dictionary has no key '{key}'"), *span)) }
                    Value::Tuple(values) => { let index = self.normalize_index(&index, values.len(), *span)?; Ok(values[index].clone()) }
                    _ => Err(self.error("indexing requires a list, tuple, or dictionary", *span)),
                }
            }
            Expr::Member { object, name, span } => {
                match self.eval(object)? {
                    Value::DeviceRoot => Ok(Value::DeviceModule(name.clone())),
                    Value::StdRoot if ["json", "time", "env", "paths", "files", "strings", "collections", "math", "stats"].contains(&name.as_str()) => Ok(Value::StdModule(name.clone())),
                    Value::StdRoot => Err(self.error(&format!("std has no module '{name}'"), *span)),
                    Value::NetRoot if name == "tcp" || name == "dns" => Ok(Value::NetModule(name.clone())),
                    Value::NetRoot => Err(self.error(&format!("net has no module '{name}'"), *span)),
                    Value::NetModule(module) => {
                        let allowed: &[&str] = match module.as_str() {
                            "tcp" => &["request"],
                            "dns" => &["resolve"],
                            _ => &[],
                        };
                        if allowed.contains(&name.as_str()) { Ok(Value::NetFunction(module, name.clone())) }
                        else { Err(self.error(&format!("net.{module} has no function '{name}'"), *span)) }
                    }
                    Value::WebRoot if name == "http" => Ok(Value::WebModule(name.clone())),
                    Value::WebRoot => Err(self.error(&format!("web has no module '{name}'"), *span)),
                    Value::WebModule(module) => {
                        let allowed: &[&str] = match module.as_str() {
                            "http" => &["get", "post"],
                            _ => &[],
                        };
                        if allowed.contains(&name.as_str()) { Ok(Value::WebFunction(module, name.clone())) }
                        else { Err(self.error(&format!("web.{module} has no function '{name}'"), *span)) }
                    }
                    Value::AiRoot if name == "text" || name == "embeddings" => Ok(Value::AiModule(name.clone())),
                    Value::AiRoot => Err(self.error(&format!("ai has no module '{name}'"), *span)),
                    Value::AiModule(module) => {
                        let allowed: &[&str] = match module.as_str() {
                            "text" => &["generate", "is_available", "provider", "models"],
                            "embeddings" => &["create", "is_available"],
                            _ => &[],
                        };
                        if allowed.contains(&name.as_str()) { Ok(Value::AiFunction(module, name.clone())) }
                        else { Err(self.error(&format!("ai.{module} has no function '{name}'"), *span)) }
                    }
                    Value::StdModule(module) => {
                        let allowed: &[&str] = match module.as_str() {
                            "json" => &["encode", "decode", "stringify", "parse"],
                            "time" => &["now", "unix_seconds", "unix_millis", "sleep_ms"],
                            "env" => &["get", "has", "args", "current_exe"],
                            "paths" => &["join", "file_name", "extension", "stem", "parent", "is_absolute", "is_file", "is_dir"],
                            "files" => &["read_text", "write_text", "append_text", "exists", "is_file", "is_dir", "file_size", "create_dir", "list_dir"],
                            "strings" => &["upper", "lower", "trim", "trim_start", "trim_end", "contains", "starts_with", "ends_with", "replace", "split", "join"],
                            "collections" => &["len", "push", "pop", "keys", "has_key", "remove", "values", "sorted", "reverse", "range", "sum"],
                            "math" => &["abs", "sqrt", "floor", "ceil", "round", "pow", "min", "max"],
                            "stats" => &["mean", "median", "variance", "standard_deviation"],
                            _ => &[],
                        };
                        if allowed.contains(&name.as_str()) { Ok(Value::StdFunction(module, name.clone())) }
                        else { Err(self.error(&format!("std.{module} has no function '{name}'"), *span)) }
                    },
                    Value::DeviceModule(module) => {
                        const METHODS: &[&str] = &["is_supported", "is_available", "capabilities", "status", "permission", "request_permission", "read", "volumes", "list", "latest", "frame", "latest_frame", "capture", "pixel", "mean_luma", "min_luma", "max_luma", "histogram", "count_above", "threshold_mask", "regions"];
                        if METHODS.contains(&name.as_str()) {
                            Ok(Value::DeviceFunction(module.clone(), name.clone()))
                        } else {
                            Err(self.error(&format!("device module has no method '{name}'"), *span))
                        }
                    }
                    Value::Module(module) => {
                        let module_ref = module.borrow();
                        if let Some(binding) = module_ref.scopes.first().and_then(|scope| scope.get(name)) {
                            Ok(binding.value.borrow().clone())
                        } else if module_ref.functions.contains_key(name) {
                            Ok(Value::FunctionRef(module.clone(), name.clone()))
                        } else {
                            Err(self.error(&format!("module has no exported member '{name}'"), *span))
                        }
                    }
                    _ => Err(self.error("member access is only supported on modules", *span)),
                }
            },
        }
    }

    fn call_device(&self, module: &str, method: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        if module == "camera" && matches!(method, "frame" | "latest_frame" | "capture") {
            if !args.is_empty() { return Err(self.error(&format!("device.camera.{method}() expects no arguments"), span)); }
            let frame = self.camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
                .ok_or_else(|| self.error("no camera frame is available; attach and start the Android camera, then poll a frame first", span))?;
            let mut values = HashMap::new();
            values.insert("width".into(), Value::Integer(frame.width as i64));
            values.insert("height".into(), Value::Integer(frame.height as i64));
            values.insert("rotation_degrees".into(), Value::Integer(frame.rotation_degrees as i64));
            values.insert("timestamp_ns".into(), Value::Integer(i64::try_from(frame.timestamp_ns).map_err(|_| self.error("camera timestamp exceeds Mosh integer range", span))?));
            values.insert("row_stride".into(), Value::Integer(i64::try_from(frame.row_stride).map_err(|_| self.error("camera row stride exceeds Mosh integer range", span))?));
            values.insert("pixel_stride".into(), Value::Integer(i64::try_from(frame.pixel_stride).map_err(|_| self.error("camera pixel stride exceeds Mosh integer range", span))?));
            values.insert("luma".into(), Value::List(Rc::new(RefCell::new(frame.luma.into_iter().map(|byte| Value::Integer(byte as i64)).collect()))));
            return Ok(Value::Dict(Rc::new(RefCell::new(values))));
        }
        if module == "camera" && method == "pixel" {
            if args.len() != 2 { return Err(self.error("device.camera.pixel(x, y) expects exactly two integer arguments", span)); }
            let (Value::Integer(x), Value::Integer(y)) = (&args[0], &args[1]) else { return Err(self.error("camera pixel coordinates must be integers", span)); };
            let frame = self.camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
                .ok_or_else(|| self.error("no camera frame is available; attach and start the Android camera, then poll a frame first", span))?;
            if *x < 0 || *y < 0 || *x >= frame.width as i64 || *y >= frame.height as i64 { return Err(self.error("camera pixel coordinates are outside the frame", span)); }
            let offset = (*y as usize).checked_mul(frame.row_stride).and_then(|v| v.checked_add((*x as usize).checked_mul(frame.pixel_stride)?)).ok_or_else(|| self.error("camera pixel offset overflow", span))?;
            return frame.luma.get(offset).copied().map(|value| Value::Integer(value as i64)).ok_or_else(|| self.error("camera pixel buffer is shorter than its declared layout", span));
        }
        if module == "camera" && matches!(method, "mean_luma" | "min_luma" | "max_luma" | "histogram" | "count_above") {
            let threshold = if method == "count_above" {
                if args.len() != 1 { return Err(self.error("device.camera.count_above(threshold) expects exactly one integer from 0 to 255", span)); }
                match args[0] {
                    Value::Integer(value) if (0..=255).contains(&value) => Some(value as u8),
                    _ => return Err(self.error("camera threshold must be an integer from 0 to 255", span)),
                }
            } else {
                if !args.is_empty() { return Err(self.error(&format!("device.camera.{method}() expects no arguments"), span)); }
                None
            };
            let frame = self.camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
                .ok_or_else(|| self.error("no camera frame is available; attach and start the Android camera, then poll a frame first", span))?;
            let mut histogram = if method == "histogram" { Some(vec![0i64; 256]) } else { None };
            let mut minimum = u8::MAX;
            let mut maximum = u8::MIN;
            let mut sum = 0u64;
            let mut count = 0u64;
            let mut above = 0i64;
            for y in 0..frame.height as usize {
                for x in 0..frame.width as usize {
                    let offset = y.checked_mul(frame.row_stride)
                        .and_then(|row| row.checked_add(x.checked_mul(frame.pixel_stride)?))
                        .ok_or_else(|| self.error("camera pixel offset overflow", span))?;
                    let pixel = *frame.luma.get(offset)
                        .ok_or_else(|| self.error("camera pixel buffer is shorter than its declared layout", span))?;
                    minimum = minimum.min(pixel);
                    maximum = maximum.max(pixel);
                    sum += pixel as u64;
                    count += 1;
                    if threshold.is_some_and(|limit| pixel > limit) { above += 1; }
                    if let Some(bins) = histogram.as_mut() { bins[pixel as usize] += 1; }
                }
            }
            return match method {
                "mean_luma" => Ok(Value::Integer((sum / count) as i64)),
                "min_luma" => Ok(Value::Integer(minimum as i64)),
                "max_luma" => Ok(Value::Integer(maximum as i64)),
                "count_above" => Ok(Value::Integer(above)),
                "histogram" => Ok(Value::List(Rc::new(RefCell::new(histogram.unwrap().into_iter().map(Value::Integer).collect())))),
                _ => unreachable!(),
            };
        }
        if module == "camera" && matches!(method, "threshold_mask" | "regions") {
            let (threshold, min_area) = match (method, args.as_slice()) {
                ("threshold_mask", [Value::Integer(value)]) if (0..=255).contains(value) => (*value as u8, 1usize),
                ("threshold_mask", _) => return Err(self.error("device.camera.threshold_mask(threshold) expects exactly one integer from 0 to 255", span)),
                ("regions", [Value::Integer(value)]) if (0..=255).contains(value) => (*value as u8, 1usize),
                ("regions", [Value::Integer(value), Value::Integer(area)]) if (0..=255).contains(value) && *area > 0 => (*value as u8, usize::try_from(*area).map_err(|_| self.error("minimum region area is too large", span))?),
                ("regions", _) => return Err(self.error("device.camera.regions(threshold, min_area=1) expects a threshold from 0 to 255 and an optional positive integer area", span)),
                _ => unreachable!(),
            };
            let frame = self.camera_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
                .ok_or_else(|| self.error("no camera frame is available; attach and start the Android camera, then poll a frame first", span))?;
            let pixel_count = (frame.width as usize).checked_mul(frame.height as usize)
                .ok_or_else(|| self.error("camera frame dimensions overflow", span))?;
            const MAX_VISION_PIXELS: usize = 1_000_000;
            if pixel_count > MAX_VISION_PIXELS {
                return Err(self.error("camera vision operation exceeds the 1000000-pixel safety limit; reduce analysis resolution", span));
            }
            let mut mask = Vec::with_capacity(pixel_count);
            for y in 0..frame.height as usize {
                for x in 0..frame.width as usize {
                    let offset = y.checked_mul(frame.row_stride).and_then(|row| row.checked_add(x.checked_mul(frame.pixel_stride)?))
                        .ok_or_else(|| self.error("camera pixel offset overflow", span))?;
                    let pixel = *frame.luma.get(offset).ok_or_else(|| self.error("camera pixel buffer is shorter than its declared layout", span))?;
                    mask.push(pixel > threshold);
                }
            }
            if method == "threshold_mask" {
                let values = mask.into_iter().map(|active| Value::Integer(if active { 1 } else { 0 })).collect();
                return Ok(Value::Dict(Rc::new(RefCell::new(HashMap::from([
                    ("width".into(), Value::Integer(frame.width as i64)),
                    ("height".into(), Value::Integer(frame.height as i64)),
                    ("threshold".into(), Value::Integer(threshold as i64)),
                    ("mask".into(), Value::List(Rc::new(RefCell::new(values)))),
                ])))));
            }
            let width = frame.width as usize;
            let height = frame.height as usize;
            let mut visited = vec![false; pixel_count];
            let mut components = Vec::new();
            let mut queue = Vec::new();
            for start in 0..pixel_count {
                if !mask[start] || visited[start] { continue; }
                visited[start] = true;
                queue.clear();
                queue.push(start);
                let mut head = 0usize;
                let (mut min_x, mut max_x) = (start % width, start % width);
                let (mut min_y, mut max_y) = (start / width, start / width);
                while head < queue.len() {
                    let index = queue[head];
                    head += 1;
                    let x = index % width;
                    let y = index / width;
                    min_x = min_x.min(x); max_x = max_x.max(x);
                    min_y = min_y.min(y); max_y = max_y.max(y);
                    if x > 0 { let n=index-1; if mask[n] && !visited[n] { visited[n]=true; queue.push(n); } }
                    if x + 1 < width { let n=index+1; if mask[n] && !visited[n] { visited[n]=true; queue.push(n); } }
                    if y > 0 { let n=index-width; if mask[n] && !visited[n] { visited[n]=true; queue.push(n); } }
                    if y + 1 < height { let n=index+width; if mask[n] && !visited[n] { visited[n]=true; queue.push(n); } }
                }
                let area = queue.len();
                if area < min_area { continue; }
                let mut fields = HashMap::new();
                fields.insert("x".into(), Value::Integer(min_x as i64));
                fields.insert("y".into(), Value::Integer(min_y as i64));
                fields.insert("width".into(), Value::Integer((max_x-min_x+1) as i64));
                fields.insert("height".into(), Value::Integer((max_y-min_y+1) as i64));
                fields.insert("area".into(), Value::Integer(area as i64));
                fields.insert("center_x".into(), Value::Float((min_x+max_x) as f64 / 2.0));
                fields.insert("center_y".into(), Value::Float((min_y+max_y) as f64 / 2.0));
                components.push(Value::Dict(Rc::new(RefCell::new(fields))));
            }
            return Ok(Value::List(Rc::new(RefCell::new(components))));
        }
        if module == "sensors" && method == "latest" {
            if !args.is_empty() { return Err(self.error("device.sensors.latest() expects no arguments", span)); }
            let event = self.sensor_event.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
                .ok_or_else(|| self.error("no live sensor event is available; attach, start, and poll an Android sensor first", span))?;
            let mut fields = HashMap::new();
            fields.insert("type".into(), Value::Integer(event.sensor_type as i64));
            fields.insert("timestamp_ns".into(), Value::Integer(i64::try_from(event.timestamp_ns).map_err(|_| self.error("sensor timestamp exceeds Mosh integer range", span))?));
            fields.insert("accuracy".into(), Value::Integer(event.accuracy as i64));
            fields.insert("values".into(), Value::List(Rc::new(RefCell::new(event.values.into_iter().map(|value| Value::Float(value as f64)).collect()))));
            return Ok(Value::Dict(Rc::new(RefCell::new(fields))));
        }
        if module == "sensors" && method == "list" {
            if !args.is_empty() { return Err(self.error("device.sensors.list() expects no arguments", span)); }
            let sensors = self.device_registry.read_sensors().map_err(|error| self.error(&error.to_string(), span))?;
            let values = sensors.into_iter().map(|sensor| {
                let mut fields = HashMap::new();
                fields.insert("type".into(), Value::Integer(sensor.sensor_type as i64));
                fields.insert("name".into(), Value::String(sensor.name));
                fields.insert("vendor".into(), Value::String(sensor.vendor));
                fields.insert("version".into(), Value::Integer(sensor.version as i64));
                fields.insert("max_range".into(), Value::Float(sensor.max_range));
                fields.insert("resolution".into(), Value::Float(sensor.resolution));
                fields.insert("power_ma".into(), Value::Float(sensor.power_ma));
                fields.insert("wake_up".into(), Value::Boolean(sensor.wake_up));
                Value::Dict(Rc::new(RefCell::new(fields)))
            }).collect();
            return Ok(Value::List(Rc::new(RefCell::new(values))));
        }
        if !args.is_empty() {
            return Err(self.error(&format!("device.{module}.{method}() expects no arguments"), span));
        }
        let canonical_module = match module {
            "ram" => "memory",
            "power" => "battery",
            "fs" => "storage",
            _ => module,
        };
        let name = format!("device.{canonical_module}");
        let capability = self.device_registry.capability(&name);
        match method {
            "is_supported" => Ok(Value::Boolean(capability.supported)),
            "is_available" => Ok(Value::Boolean(capability.supported && capability.available)),
            "capabilities" | "status" => {
                let mut values = HashMap::new();
                values.insert("module".into(), Value::String(capability.module));
                values.insert("platform".into(), Value::String(format!("{:?}", capability.platform).to_lowercase()));
                values.insert("supported".into(), Value::Boolean(capability.supported));
                values.insert("available".into(), Value::Boolean(capability.available));
                values.insert("permission".into(), Value::String(permission_name(capability.permission).into()));
                values.insert("features".into(), Value::List(Rc::new(RefCell::new(
                    capability.features.into_iter().map(Value::String).collect()
                ))));
                values.insert("limitations".into(), Value::List(Rc::new(RefCell::new(
                    capability.limitations.into_iter().map(Value::String).collect()
                ))));
                Ok(Value::Dict(Rc::new(RefCell::new(values))))
            }
            "permission" => {
                if !capability.supported {
                    return Ok(Value::String("unknown".into()));
                }
                let state = self.device_registry.permission_state(&name)
                    .map_err(|error| self.error(&error.to_string(), span))?;
                Ok(Value::String(permission_name(state).into()))
            }
            "read" if canonical_module == "battery" => {
                let reading = self.device_registry.read_battery()
                    .map_err(|error| self.error(&error.to_string(), span))?;
                let mut values = HashMap::new();
                values.insert("present".into(), Value::Boolean(reading.present));
                values.insert("capacity_percent".into(), reading.capacity_percent.map(Value::Float).unwrap_or(Value::Nil));
                values.insert("state".into(), reading.state.map(Value::String).unwrap_or(Value::Nil));
                values.insert("voltage_mv".into(), reading.voltage_mv.map(Value::Float).unwrap_or(Value::Nil));
                values.insert("current_ma".into(), reading.current_ma.map(Value::Float).unwrap_or(Value::Nil));
                values.insert("temperature_c".into(), reading.temperature_c.map(Value::Float).unwrap_or(Value::Nil));
                values.insert("technology".into(), reading.technology.map(Value::String).unwrap_or(Value::Nil));
                Ok(Value::Dict(Rc::new(RefCell::new(values))))
            }
            "read" if canonical_module == "memory" => {
                let reading = self.device_registry.read_memory()
                    .map_err(|error| self.error(&error.to_string(), span))?;
                let mut values = HashMap::new();
                values.insert("total_bytes".into(), Value::Integer(i64::try_from(reading.total_bytes).map_err(|_| self.error("total memory exceeds Mosh integer range", span))?));
                values.insert("available_bytes".into(), Value::Integer(i64::try_from(reading.available_bytes).map_err(|_| self.error("available memory exceeds Mosh integer range", span))?));
                values.insert("free_bytes".into(), Value::Integer(i64::try_from(reading.free_bytes).map_err(|_| self.error("free memory exceeds Mosh integer range", span))?));
                values.insert("swap_total_bytes".into(), Value::Integer(i64::try_from(reading.swap_total_bytes).map_err(|_| self.error("swap memory exceeds Mosh integer range", span))?));
                values.insert("swap_free_bytes".into(), Value::Integer(i64::try_from(reading.swap_free_bytes).map_err(|_| self.error("free swap memory exceeds Mosh integer range", span))?));
                Ok(Value::Dict(Rc::new(RefCell::new(values))))
            }
            "read" if canonical_module == "cpu" => {
                let reading = self.device_registry.read_cpu()
                    .map_err(|error| self.error(&error.to_string(), span))?;
                let mut values = HashMap::new();
                values.insert("model".into(), Value::String(reading.model));
                values.insert("architecture".into(), Value::String(reading.architecture));
                values.insert("logical_cores".into(), Value::Integer(reading.logical_cores as i64));
                values.insert("frequency_mhz".into(), reading.frequency_mhz.map(Value::Float).unwrap_or(Value::Nil));
                Ok(Value::Dict(Rc::new(RefCell::new(values))))
            }
            "volumes" if canonical_module == "storage" => {
                let volumes = self.device_registry.read_storage_volumes()
                    .map_err(|error| self.error(&error.to_string(), span))?;
                let values = volumes.into_iter().map(|volume| {
                    let mut fields = HashMap::new();
                    fields.insert("source".into(), Value::String(volume.source));
                    fields.insert("mount_point".into(), Value::String(volume.mount_point));
                    fields.insert("filesystem".into(), Value::String(volume.filesystem));
                    fields.insert("options".into(), Value::String(volume.options));
                    fields.insert("read_only".into(), Value::Boolean(volume.read_only));
                    Value::Dict(Rc::new(RefCell::new(fields)))
                }).collect();
                Ok(Value::List(Rc::new(RefCell::new(values))))
            }
            "volumes" => Err(self.error(&format!("device.{module}.volumes() is not implemented by the active backend"), span)),
            "read" => Err(self.error(&format!("device.{module}.read() is not implemented by the active backend"), span)),
            "request_permission" => {
                let state = self.device_registry.request_permission(&name)
                    .map_err(|error| self.error(&error.to_string(), span))?;
                Ok(Value::String(permission_name(state).into()))
            }
            _ => Err(self.error(&format!("unknown device method '{method}'"), span)),
        }
    }

    fn call(&mut self, name: &str, arguments: Vec<RuntimeArgument>, span: Span) -> Result<Value, RuntimeError> {
        let mut args = Vec::with_capacity(arguments.len());
        let mut mutable_references = Vec::with_capacity(arguments.len());
        let mut shared_references = Vec::with_capacity(arguments.len());
        for argument in arguments {
            match argument {
                RuntimeArgument::Value(value) => { args.push(value); mutable_references.push(None); shared_references.push(None); }
                RuntimeArgument::SharedReference(cell) => { args.push(cell.borrow().clone()); mutable_references.push(None); shared_references.push(Some(cell)); }
                RuntimeArgument::MutableReference(cell) => { args.push(cell.borrow().clone()); mutable_references.push(Some(cell)); shared_references.push(None); }
            }
        }
        if let Some(declaration) = self.c_functions.get(name).cloned() {
            if mutable_references.iter().any(Option::is_some) || shared_references.iter().any(Option::is_some) {
                return Err(self.error("native C functions do not accept Mosh reference arguments", span));
            }
            return unsafe { self.invoke_c_function(&declaration, &args) }
                .map_err(|message| self.error(&message, span));
        }
        if crate::builtins::is_builtin(name) && name != "print" && (mutable_references.iter().any(Option::is_some) || shared_references.iter().any(Option::is_some)) {
            return Err(self.error("built-in functions do not accept explicit reference arguments", span));
        }
        for index in 0..mutable_references.len() {
            if let Some(exclusive) = &mutable_references[index] {
                for other in 0..args.len() {
                    if other != index {
                        let aliases = mutable_references[other].as_ref().is_some_and(|cell| Rc::ptr_eq(exclusive, cell))
                            || shared_references[other].as_ref().is_some_and(|cell| Rc::ptr_eq(exclusive, cell));
                        if aliases { return Err(self.error("conflicting reference arguments: an exclusive reference cannot alias another argument", span)); }
                    }
                }
            }
        }
        match name {
            "modules" => {
                if !args.is_empty() { return Err(self.error("modules() expects no arguments", span)); }
                let names = self.module_registry.namespaces().map(|name| Value::String(name.to_owned())).collect();
                Ok(Value::List(Rc::new(RefCell::new(names))))
            }
            "implemented_modules" => {
                if !args.is_empty() { return Err(self.error("implemented_modules() expects no arguments", span)); }
                let names = self.module_registry.implemented_namespaces().map(|name| Value::String(name.to_owned())).collect();
                Ok(Value::List(Rc::new(RefCell::new(names))))
            }
            "module_info" => {
                if args.len() != 1 { return Err(self.error("module_info() expects exactly one namespace string", span)); }
                let Value::String(namespace) = &args[0] else { return Err(self.error("module_info() namespace must be a string", span)); };
                let Some(descriptor) = self.module_registry.get(namespace) else {
                    return Err(self.error(&format!("unknown module namespace '{namespace}'"), span));
                };
                let mut info = HashMap::new();
                info.insert("namespace".into(), Value::String(descriptor.namespace.into()));
                info.insert("implemented".into(), Value::Boolean(descriptor.implemented));
                info.insert("description".into(), Value::String(descriptor.description.into()));
                info.insert("modules".into(), Value::List(Rc::new(RefCell::new(
                    descriptor.modules.iter().map(|name| Value::String((*name).into())).collect()
                ))));
                Ok(Value::Dict(Rc::new(RefCell::new(info))))
            }
            "type" => {
                if args.len() != 1 { return Err(self.error("type() expects exactly one argument", span)); }
                let kind = match &args[0] {
                    Value::Integer(_) => "int", Value::Float(_) => "float",
                    Value::String(_) => "string", Value::Boolean(_) => "bool",
                    Value::List(_) => "list", Value::Dict(_) => "dict",
                    Value::Tuple(_) => "tuple", Value::Reference(_, _) => "reference", Value::Module(_) => "module",
                    Value::FunctionRef(_, _) => "function", Value::DeviceRoot => "device_namespace",
                    Value::DeviceModule(_) => "device_module", Value::DeviceFunction(_, _) => "function", Value::StdRoot => "module_namespace", Value::StdModule(_) => "module", Value::StdFunction(_, _) => "function",
                    Value::NetRoot | Value::WebRoot => "module_namespace", Value::NetModule(_) | Value::WebModule(_) => "module",
                    Value::NetFunction(_, _) | Value::WebFunction(_, _) | Value::AiFunction(_, _) => "function", Value::AiRoot => "module_namespace", Value::AiModule(_) => "module", Value::Nil => "nil",
                };
                Ok(Value::String(kind.to_owned()))
            }
            "str" => {
                if args.len() != 1 { return Err(self.error("str() expects exactly one argument", span)); }
                Ok(Value::String(args[0].to_string()))
            }
            "int" => {
                if args.len() != 1 { return Err(self.error("int() expects exactly one argument", span)); }
                match &args[0] {
                    Value::Integer(value) => Ok(Value::Integer(*value)),
                    Value::Float(value) if value.is_finite() && *value >= i64::MIN as f64 && *value < 9_223_372_036_854_775_808.0 => Ok(Value::Integer(value.trunc() as i64)),
                    Value::String(value) => value.parse::<i64>().map(Value::Integer).map_err(|_| self.error("int() cannot convert this string to an integer", span)),
                    _ => Err(self.error("int() expects an integer, finite float, or integer string", span)),
                }
            }
            "float" => {
                if args.len() != 1 { return Err(self.error("float() expects exactly one argument", span)); }
                match &args[0] {
                    Value::Integer(value) => Ok(Value::Float(*value as f64)),
                    Value::Float(value) => Ok(Value::Float(*value)),
                    Value::String(value) => value.parse::<f64>().ok().filter(|v| v.is_finite()).map(Value::Float).ok_or_else(|| self.error("float() cannot convert this string to a finite number", span)),
                    _ => Err(self.error("float() expects an integer, float, or numeric string", span)),
                }
            }
            "abs" => {
                if args.len() != 1 { return Err(self.error("abs() expects exactly one number", span)); }
                match &args[0] {
                    Value::Integer(value) => value.checked_abs().map(Value::Integer).ok_or_else(|| self.error("abs() integer overflow", span)),
                    Value::Float(value) => Ok(Value::Float(value.abs())),
                    _ => Err(self.error("abs() argument must be a number", span)),
                }
            }
            "sqrt" | "floor" | "ceil" | "round" => {
                if args.len() != 1 { return Err(self.error(&format!("{name}() expects exactly one number"), span)); }
                let value = match &args[0] { Value::Integer(v) => *v as f64, Value::Float(v) => *v, _ => return Err(self.error(&format!("{name}() argument must be a number"), span)) };
                if name == "sqrt" && value < 0.0 { return Err(self.error("sqrt() cannot accept a negative number", span)); }
                let result = match name { "sqrt" => value.sqrt(), "floor" => value.floor(), "ceil" => value.ceil(), _ => value.round() };
                if !result.is_finite() { return Err(self.error(&format!("{name}() result is not finite"), span)); }
                Ok(Value::Float(result))
            }
            "pow" => {
                if args.len() != 2 { return Err(self.error("pow() expects two numbers", span)); }
                match (&args[0], &args[1]) {
                    (Value::Integer(base), Value::Integer(exponent)) if *exponent >= 0 && *exponent <= u32::MAX as i64 => base.checked_pow(*exponent as u32).map(Value::Integer).ok_or_else(|| self.error("pow() integer overflow", span)),
                    (Value::Integer(base), Value::Integer(exponent)) if *exponent < 0 => {
                        if *base == 0 { return Err(self.error("pow() division by zero", span)); }
                        Ok(Value::Float((*base as f64).powf(*exponent as f64)))
                    }
                    (Value::Integer(a), Value::Float(b)) => Ok(Value::Float((*a as f64).powf(*b))),
                    (Value::Float(a), Value::Integer(b)) => Ok(Value::Float(a.powf(*b as f64))),
                    (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.powf(*b))),
                    _ => Err(self.error("pow() arguments must be numbers", span)),
                }
            }
            "min" | "max" => {
                if args.is_empty() { return Err(self.error(&format!("{name}() expects at least one number"), span)); }
                let has_float = args.iter().any(|v| matches!(v, Value::Float(_)));
                if !has_float {
                    let mut numbers = Vec::with_capacity(args.len());
                    for value in &args {
                        let Value::Integer(number) = value else { return Err(self.error(&format!("{name}() arguments must all be numbers"), span)); };
                        numbers.push(*number);
                    }
                    let selected = if name == "min" { *numbers.iter().min().unwrap() } else { *numbers.iter().max().unwrap() };
                    Ok(Value::Integer(selected))
                } else {
                    let mut numbers = Vec::with_capacity(args.len());
                    for value in &args {
                        match value {
                            Value::Integer(v) => numbers.push(*v as f64),
                            Value::Float(v) => numbers.push(*v),
                            _ => return Err(self.error(&format!("{name}() arguments must all be numbers"), span)),
                        }
                    }
                    let selected = if name == "min" { numbers.into_iter().fold(f64::INFINITY, f64::min) } else { numbers.into_iter().fold(f64::NEG_INFINITY, f64::max) };
                    Ok(Value::Float(selected))
                }
            }
            "sum" => {
                if args.len() != 1 { return Err(self.error("sum() expects exactly one list or tuple", span)); }
                let values = match &args[0] { Value::List(v) => v.borrow().clone(), Value::Tuple(v) => v.clone(), _ => return Err(self.error("sum() expects a list or tuple", span)) };
                let mut integer_total = 0i64;
                let mut float_total = 0.0f64;
                let mut has_float = false;
                for value in values {
                    match value {
                        Value::Integer(v) if !has_float => integer_total = integer_total.checked_add(v).ok_or_else(|| self.error("sum() integer overflow", span))?,
                        Value::Integer(v) => float_total += v as f64,
                        Value::Float(v) => { if !has_float { float_total = integer_total as f64; has_float = true; } float_total += v; }
                        _ => return Err(self.error("sum() values must all be numbers", span)),
                    }
                }
                if has_float { Ok(Value::Float(float_total)) } else { Ok(Value::Integer(integer_total)) }
            }
            "range" => {
                if !(1..=3).contains(&args.len()) { return Err(self.error("range() expects one, two, or three integer arguments", span)); }
                let mut numbers = Vec::with_capacity(args.len());
                for value in &args {
                    let Value::Integer(number) = value else { return Err(self.error("range() arguments must be integers", span)); };
                    numbers.push(*number);
                }
                let (start, stop, step) = match numbers.as_slice() { [stop] => (0, *stop, 1), [start, stop] => (*start, *stop, 1), [start, stop, step] => (*start, *stop, *step), _ => unreachable!() };
                if step == 0 { return Err(self.error("range() step cannot be zero", span)); }
                let mut values = Vec::new();
                let mut current = start;
                while if step > 0 { current < stop } else { current > stop } {
                    if values.len() >= 1_000_000 { return Err(self.error("range() exceeds the 1,000,000 item safety limit", span)); }
                    values.push(Value::Integer(current));
                    // If the next step overflows i64, it is necessarily beyond
                    // the representable stop bound in the direction of travel.
                    // Python-style range semantics therefore finish the sequence
                    // instead of reporting an overflow after its final valid item.
                    let Some(next) = current.checked_add(step) else { break; };
                    current = next;
                }
                Ok(Value::List(Rc::new(RefCell::new(values))))
            }
            "len" => {
                if args.len() != 1 { return Err(self.error("len() expects exactly one argument", span)); }
                let length = match &args[0] {
                    Value::List(values) => values.borrow().len(),
                    Value::Dict(values) => values.borrow().len(),
                    Value::Tuple(values) => values.len(),
                    Value::String(value) => value.chars().count(),
                    _ => return Err(self.error("len() expects a list, dictionary, tuple, or string", span)),
                };
                Ok(Value::Integer(length as i64))
            }
            "push" => {
                if args.len() != 2 { return Err(self.error("push() expects a list and a value", span)); }
                let Value::List(values) = &args[0] else {
                    return Err(self.error("push() first argument must be a list", span));
                };
                values.borrow_mut().push(args[1].clone());
                Ok(Value::Nil)
            }
            "pop" => {
                if args.len() != 1 { return Err(self.error("pop() expects exactly one list", span)); }
                let Value::List(values) = &args[0] else {
                    return Err(self.error("pop() argument must be a list", span));
                };
                values.borrow_mut().pop().ok_or_else(|| self.error("cannot pop from an empty list", span))
            }
            "keys" => {
                if args.len() != 1 { return Err(self.error("keys() expects exactly one dictionary", span)); }
                let Value::Dict(entries) = &args[0] else { return Err(self.error("keys() argument must be a dictionary", span)); };
                let mut keys: Vec<_> = entries.borrow().keys().cloned().collect(); keys.sort();
                Ok(Value::List(Rc::new(RefCell::new(keys.into_iter().map(Value::String).collect()))))
            }
            "has_key" => {
                if args.len() != 2 { return Err(self.error("has_key() expects a dictionary and string key", span)); }
                let Value::Dict(entries) = &args[0] else { return Err(self.error("has_key() first argument must be a dictionary", span)); };
                let Value::String(key) = &args[1] else { return Err(self.error("has_key() key must be a string", span)); };
                Ok(Value::Boolean(entries.borrow().contains_key(key)))
            }
            "remove" => {
                if args.len() != 2 { return Err(self.error("remove() expects a dictionary and string key", span)); }
                let Value::Dict(entries) = &args[0] else { return Err(self.error("remove() first argument must be a dictionary", span)); };
                let Value::String(key) = &args[1] else { return Err(self.error("remove() key must be a string", span)); };
                Ok(entries.borrow_mut().remove(key).unwrap_or(Value::Nil))
            }
            "values" => {
                if args.len() != 1 { return Err(self.error("values() expects exactly one dictionary", span)); }
                let Value::Dict(entries) = &args[0] else { return Err(self.error("values() argument must be a dictionary", span)); };
                let entries = entries.borrow();
                let mut keys: Vec<_> = entries.keys().collect();
                keys.sort();
                let mut seen = HashMap::new();
                let values = keys.into_iter()
                    .map(|key| deep_clone_value(&entries[key], &mut seen))
                    .collect();
                Ok(Value::List(Rc::new(RefCell::new(values))))
            }
            "sorted" => {
                if args.len() != 1 { return Err(self.error("sorted() expects exactly one list or tuple", span)); }
                let mut values = match &args[0] {
                    Value::List(values) => values.borrow().clone(),
                    Value::Tuple(values) => values.clone(),
                    _ => return Err(self.error("sorted() expects a list or tuple", span)),
                };
                let numeric = values.iter().all(|v| matches!(v, Value::Integer(_) | Value::Float(_)));
                let strings = values.iter().all(|v| matches!(v, Value::String(_)));
                if !numeric && !strings && !values.is_empty() {
                    return Err(self.error("sorted() values must all be numbers or all be strings", span));
                }
                if numeric {
                    values.sort_by(|a, b| match (a, b) {
                        (Value::Integer(a), Value::Integer(b)) => a.cmp(b),
                        (Value::Integer(a), Value::Float(b)) => (*a as f64).partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
                        (Value::Float(a), Value::Integer(b)) => a.partial_cmp(&(*b as f64)).unwrap_or(std::cmp::Ordering::Equal),
                        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
                        _ => unreachable!(),
                    });
                } else {
                    values.sort_by(|a, b| {
                        let (Value::String(a), Value::String(b)) = (a, b) else { unreachable!() };
                        a.cmp(b)
                    });
                }
                Ok(Value::List(Rc::new(RefCell::new(values))))
            }
            "reverse" => {
                if args.len() != 1 { return Err(self.error("reverse() expects exactly one list, tuple, or string", span)); }
                match &args[0] {
                    Value::List(values) => {
                        let mut seen = HashMap::new();
                        let mut reversed: Vec<_> = values.borrow().iter()
                            .map(|value| deep_clone_value(value, &mut seen))
                            .collect();
                        reversed.reverse();
                        Ok(Value::List(Rc::new(RefCell::new(reversed))))
                    }
                    Value::Tuple(values) => {
                        let mut seen = HashMap::new();
                        let mut reversed: Vec<_> = values.iter()
                            .map(|value| deep_clone_value(value, &mut seen))
                            .collect();
                        reversed.reverse();
                        Ok(Value::List(Rc::new(RefCell::new(reversed))))
                    }
                    Value::String(value) => Ok(Value::String(value.chars().rev().collect())),
                    _ => Err(self.error("reverse() expects a list, tuple, or string", span)),
                }
            }
            "upper" | "lower" | "trim" | "trim_start" | "trim_end" => {
                if args.len() != 1 { return Err(self.error("string transformation expects exactly one argument", span)); }
                let Value::String(value) = &args[0] else { return Err(self.error("string transformation expects a string", span)); };
                Ok(Value::String(match name { "upper" => value.to_uppercase(), "lower" => value.to_lowercase(), "trim" => value.trim().to_owned(), "trim_start" => value.trim_start().to_owned(), _ => value.trim_end().to_owned() }))
            }
            "contains" | "starts_with" | "ends_with" => {
                if args.len() != 2 { return Err(self.error("string predicate expects two string arguments", span)); }
                let (Value::String(value), Value::String(pattern)) = (&args[0], &args[1]) else { return Err(self.error("string predicate arguments must be strings", span)); };
                Ok(Value::Boolean(match name { "contains" => value.contains(pattern), "starts_with" => value.starts_with(pattern), _ => value.ends_with(pattern) }))
            }
            "replace" => {
                if args.len() != 3 { return Err(self.error("replace() expects a string, search text, and replacement", span)); }
                let (Value::String(value), Value::String(from), Value::String(to)) = (&args[0], &args[1], &args[2]) else { return Err(self.error("replace() arguments must be strings", span)); };
                Ok(Value::String(value.replace(from, to)))
            }
            "split" => {
                if args.len() != 2 { return Err(self.error("split() expects a string and separator", span)); }
                let (Value::String(value), Value::String(separator)) = (&args[0], &args[1]) else { return Err(self.error("split() arguments must be strings", span)); };
                if separator.is_empty() { return Err(self.error("split() separator cannot be empty", span)); }
                Ok(Value::List(Rc::new(RefCell::new(value.split(separator).map(|part| Value::String(part.to_owned())).collect()))))
            }
            "join" => {
                if args.len() != 2 { return Err(self.error("join() expects a list of strings and a separator", span)); }
                let Value::List(values) = &args[0] else { return Err(self.error("join() first argument must be a list", span)); };
                let Value::String(separator) = &args[1] else { return Err(self.error("join() separator must be a string", span)); };
                let values = values.borrow();
                let mut parts = Vec::with_capacity(values.len());
                for value in values.iter() { let Value::String(part) = value else { return Err(self.error("join() list must contain only strings", span)); }; parts.push(part.as_str()); }
                Ok(Value::String(parts.join(separator)))
            }
            "read_text" => {
                if args.len() != 1 { return Err(self.error("read_text() expects one path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("read_text() path must be a string", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                dir.read_to_string(&sandbox_path).map(Value::String)
                    .map_err(|e| self.error(&format!("read_text() failed for '{path}': {e}"), span))
            }
            "write_text" | "append_text" => {
                if args.len() != 2 { return Err(self.error("write_text()/append_text() expect a path and text", span)); }
                let (Value::String(path), Value::String(contents)) = (&args[0], &args[1]) else { return Err(self.error("file path and contents must be strings", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let result = if name == "write_text" { dir.write(&sandbox_path, contents.as_bytes()) } else {
                    let mut options = cap_std::fs::OpenOptions::new();
                    options.create(true).append(true).write(true);
                    dir.open_with(&sandbox_path, &options).and_then(|mut file| file.write_all(contents.as_bytes()))
                };
                result.map(|_| Value::Nil).map_err(|e| self.error(&format!("{name}() failed for '{path}': {e}"), span))
            }
            "file_exists" => {
                if args.len() != 1 { return Err(self.error("file_exists() expects one path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("file_exists() path must be a string", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                match dir.metadata(&sandbox_path) {
                    Ok(_) => Ok(Value::Boolean(true)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Value::Boolean(false)),
                    Err(error) => Err(self.error(&format!("file_exists() failed for '{path}': {error}"), span)),
                }
            }
            "create_dir" => {
                if args.len() != 1 { return Err(self.error("create_dir() expects one path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("create_dir() path must be a string", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                dir.create_dir_all(&sandbox_path).map(|_| Value::Nil)
                    .map_err(|e| self.error(&format!("create_dir() failed for '{path}': {e}"), span))
            }
            "path_join" => {
                if args.is_empty() { return Err(self.error("path_join() expects at least one path string", span)); }
                let mut path = PathBuf::new();
                for value in &args {
                    let Value::String(part) = value else { return Err(self.error("path_join() arguments must be strings", span)); };
                    path.push(part);
                }
                Ok(Value::String(path.to_string_lossy().into_owned()))
            }
            "is_file" | "is_dir" => {
                if args.len() != 1 { return Err(self.error(&format!("{name}() expects one path string"), span)); }
                let Value::String(path) = &args[0] else { return Err(self.error(&format!("{name}() path must be a string"), span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                match dir.metadata(&sandbox_path) {
                    Ok(metadata) => Ok(Value::Boolean(if name == "is_file" { metadata.is_file() } else { metadata.is_dir() })),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Value::Boolean(false)),
                    Err(error) => Err(self.error(&format!("{name}() failed for '{path}': {error}"), span)),
                }
            }
            "file_size" => {
                if args.len() != 1 { return Err(self.error("file_size() expects one path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("file_size() path must be a string", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let metadata = dir.metadata(&sandbox_path)
                    .map_err(|e| self.error(&format!("file_size() failed for '{path}': {e}"), span))?;
                if !metadata.is_file() { return Err(self.error("file_size() path is not a file", span)); }
                let size = i64::try_from(metadata.len()).map_err(|_| self.error("file is too large", span))?;
                Ok(Value::Integer(size))
            }
            "list_dir" => {
                if args.len() != 1 { return Err(self.error("list_dir() expects one directory path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("list_dir() path must be a string", span)); };
                let sandbox_path = self.sandboxed_file_path(path, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let entries = dir.read_dir(&sandbox_path).map_err(|e| self.error(&format!("list_dir() failed for '{path}': {e}"), span))?;
                let mut names = entries.map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
                    .collect::<Result<Vec<_>, _>>().map_err(|e| self.error(&format!("list_dir() failed for '{path}': {e}"), span))?;
                names.sort();
                Ok(Value::List(Rc::new(RefCell::new(names.into_iter().map(Value::String).collect()))))
            }
            "current_dir" => {
                if !args.is_empty() { return Err(self.error("current_dir() expects no arguments", span)); }
                std::env::current_dir().map(|p| Value::String(p.to_string_lossy().into_owned()))
                    .map_err(|e| self.error(&format!("current_dir() failed: {e}"), span))
            }
            "absolute_path" => {
                if args.len() != 1 { return Err(self.error("absolute_path() expects one path string", span)); }
                let Value::String(path) = &args[0] else { return Err(self.error("absolute_path() path must be a string", span)); };
                let path = Path::new(path);
                let absolute = if path.is_absolute() { path.to_path_buf() } else {
                    std::env::current_dir().map_err(|e| self.error(&format!("absolute_path() failed: {e}"), span))?.join(path)
                };
                Ok(Value::String(absolute.to_string_lossy().into_owned()))
            }
            "assert" => {
                if !(1..=2).contains(&args.len()) {
                    return Err(self.error("assert() expects a condition and an optional message", span));
                }
                let message = match args.get(1) {
                    Some(Value::String(message)) => message.as_str(),
                    Some(_) => return Err(self.error("assert() message must be a string", span)),
                    None => "assertion failed",
                };
                if self.truthy(&args[0]) {
                    Ok(Value::Nil)
                } else {
                    Err(self.error(message, span))
                }
            }
            "print" => {
                for (index, value) in args.iter().enumerate() {
                    if index > 0 { print!(" "); }
                    print!("{value}");
                }
                println!();
                Ok(Value::Nil)
            }
            "input" => {
                if args.len() > 1 { return Err(self.error("input() accepts zero or one prompt argument", span)); }
                if let Some(prompt) = args.first() { print!("{prompt}"); io::stdout().flush().ok(); }
                let mut line = String::new();
                io::stdin().read_line(&mut line).map_err(|e| self.error(&format!("input failed: {e}"), span))?;
                if line.ends_with('\n') { line.pop(); if line.ends_with('\r') { line.pop(); } }
                Ok(Value::String(line))
            }
            _ => {
                let Some(function) = self.functions.get(name).cloned() else {
                    return Err(self.error(&format!("undefined function '{name}'"), span));
                };
                if args.len() != function.params.len() {
                    return Err(self.error(&format!("function '{name}' expects {} argument(s), got {}", function.params.len(), args.len()), span));
                }
                self.scopes.push(HashMap::new());
                for (index, (param, value)) in function.params.iter().zip(args.into_iter()).enumerate() {
                    let expected = param.ty.name.as_str();
                    let reference_contract = crate::parser::reference_type_parts(expected);
                    let valid = if let Some((_, requires_mutable, inner)) = reference_contract {
                        let has_reference = mutable_references[index].is_some() || shared_references[index].is_some();
                        has_reference && (!requires_mutable || mutable_references[index].is_some())
                            && runtime_type_matches(&value, inner)
                    } else {
                        runtime_type_matches(&value, expected)
                    };
                    if !valid {
                        self.scopes.pop();
                        return Err(self.error(&format!("function '{name}' parameter '{}' expects {}, found {}", param.name, param.ty.name, runtime_type_name(&value)), param.span));
                    }
                    let is_mutable_reference = mutable_references[index].is_some();
                    let expects_mutable = reference_contract.is_some_and(|(_, mutable, _)| mutable);
                    let expects_shared = reference_contract.is_some_and(|(_, mutable, _)| !mutable);
                    let cell = mutable_references[index].clone()
                        .or_else(|| shared_references[index].clone())
                        .unwrap_or_else(|| Rc::new(RefCell::new(value)));
                    let mutable = if expects_shared { false } else if expects_mutable { true } else { is_mutable_reference || shared_references[index].is_none() };
                    let read_only_reference = expects_shared || shared_references[index].is_some();
                    self.scopes.last_mut().unwrap().insert(param.name.clone(), Binding { value: cell, mutable, read_only_reference });
                }
                self.return_reference_scopes.push(function.return_type.as_ref().is_some_and(|ty| ty.name.starts_with('&')));
                self.return_mutable_reference_scopes.push(function.return_type.as_ref().and_then(|ty| crate::parser::reference_type_parts(&ty.name)).is_some_and(|(_, mutable, _)| mutable));
                let result = self.execute_block(&function.body, false);
                self.return_mutable_reference_scopes.pop();
                self.return_reference_scopes.pop();
                self.scopes.pop();
                let value = match result? { Flow::Continue => Value::Nil, Flow::Return(value) => value };
                if let Some(expected) = &function.return_type {
                    if !runtime_type_matches(&value, &expected.name) {
                        return Err(self.error(&format!("function '{name}' return type mismatch: expected {}, found {}", expected.name, runtime_type_name(&value)), expected.span));
                    }
                }
                Ok(value)
            }
        }
    }

    fn binary(&self, lhs: Value, op: &TokenKind, rhs: Value, span: Span) -> Result<Value, RuntimeError> {
        use TokenKind::*;
        match (lhs, op, rhs) {
            (Value::String(a), Plus, Value::String(b)) => Ok(Value::String(a + &b)),
            (Value::Integer(a), Plus, Value::Integer(b)) => a.checked_add(b).map(Value::Integer).ok_or_else(|| self.error_with_code(RuntimeErrorCode::MathOverflow, "integer overflow", span)),
            (Value::Integer(a), Minus, Value::Integer(b)) => a.checked_sub(b).map(Value::Integer).ok_or_else(|| self.error("integer overflow", span)),
            (Value::Integer(a), Star, Value::Integer(b)) => a.checked_mul(b).map(Value::Integer).ok_or_else(|| self.error("integer overflow", span)),
            (Value::Integer(_), Slash, Value::Integer(0)) | (Value::Integer(_), Percent, Value::Integer(0)) => Err(self.error_with_code(RuntimeErrorCode::MathDivisionByZero, "division by zero", span)),
            (Value::Integer(a), Slash, Value::Integer(b)) => a.checked_div(b).map(Value::Integer).ok_or_else(|| self.error("integer overflow", span)),
            (Value::Integer(a), Percent, Value::Integer(b)) => a.checked_rem(b).map(Value::Integer).ok_or_else(|| self.error("integer overflow", span)),
            (Value::Float(a), Plus, Value::Float(b)) => Ok(Value::Float(a + b)),
            (Value::Float(a), Minus, Value::Float(b)) => Ok(Value::Float(a - b)),
            (Value::Float(a), Star, Value::Float(b)) => Ok(Value::Float(a * b)),
            (Value::Float(_), Slash, Value::Float(b)) if b == 0.0 => Err(self.error("division by zero", span)),
            (Value::Float(a), Slash, Value::Float(b)) => Ok(Value::Float(a / b)),
            (Value::Integer(a), Equal, Value::Integer(b)) => Ok(Value::Boolean(a == b)),
            (Value::Float(a), Equal, Value::Float(b)) => Ok(Value::Boolean(a == b)),
            (Value::String(a), Equal, Value::String(b)) => Ok(Value::Boolean(a == b)),
            (Value::Boolean(a), Equal, Value::Boolean(b)) => Ok(Value::Boolean(a == b)),
            (Value::Nil, Equal, Value::Nil) => Ok(Value::Boolean(true)),
            (Value::Integer(a), NotEqual, Value::Integer(b)) => Ok(Value::Boolean(a != b)),
            (Value::String(a), NotEqual, Value::String(b)) => Ok(Value::Boolean(a != b)),
            (Value::Boolean(a), NotEqual, Value::Boolean(b)) => Ok(Value::Boolean(a != b)),
            (Value::Integer(a), Less, Value::Integer(b)) => Ok(Value::Boolean(a < b)),
            (Value::Integer(a), LessEqual, Value::Integer(b)) => Ok(Value::Boolean(a <= b)),
            (Value::Integer(a), Greater, Value::Integer(b)) => Ok(Value::Boolean(a > b)),
            (Value::Integer(a), GreaterEqual, Value::Integer(b)) => Ok(Value::Boolean(a >= b)),
            (Value::Float(a), Less, Value::Float(b)) => Ok(Value::Boolean(a < b)),
            (Value::Float(a), LessEqual, Value::Float(b)) => Ok(Value::Boolean(a <= b)),
            (Value::Float(a), Greater, Value::Float(b)) => Ok(Value::Boolean(a > b)),
            (Value::Float(a), GreaterEqual, Value::Float(b)) => Ok(Value::Boolean(a >= b)),
            (a, Pipe, b) => Ok(Value::Boolean(self.truthy(&a) || self.truthy(&b))),
            (a, Ampersand, b) => Ok(Value::Boolean(self.truthy(&a) && self.truthy(&b))),
            (_, _, _) => Err(self.error("operator is not defined for these value types", span)),
        }
    }

    fn truthy(&self, value: &Value) -> bool {
        match value {
            Value::Boolean(v) => *v,
            Value::Integer(v) => *v != 0,
            Value::Float(v) => *v != 0.0,
            Value::String(v) => !v.is_empty(),
            Value::List(v) => !v.borrow().is_empty(),
            Value::Dict(v) => !v.borrow().is_empty(),
            Value::Tuple(v) => !v.is_empty(),
            Value::Reference(reference, _) => reference.upgrade().is_some_and(|cell| self.truthy(&cell.borrow())),
            Value::Module(_) | Value::FunctionRef(_, _) | Value::DeviceRoot | Value::DeviceModule(_) | Value::DeviceFunction(_, _) | Value::StdRoot | Value::StdModule(_) | Value::StdFunction(_, _) | Value::NetRoot | Value::NetModule(_) | Value::NetFunction(_, _) | Value::WebRoot | Value::WebModule(_) | Value::WebFunction(_, _) | Value::AiRoot | Value::AiModule(_) | Value::AiFunction(_, _) => true,
            Value::Nil => false,
        }
    }

    fn normalize_index(&self, value: &Value, length: usize, span: Span) -> Result<usize, RuntimeError> {
        let Value::Integer(index) = value else {
            return Err(self.error("list index must be an integer", span));
        };
        let normalized = if *index < 0 { length as i64 + *index } else { *index };
        if normalized < 0 || normalized as usize >= length {
            return Err(self.error(&format!("list index {index} is out of range for length {length}"), span));
        }
        Ok(normalized as usize)
    }

    fn error(&self, message: &str, span: Span) -> RuntimeError {
        self.error_with_code(RuntimeErrorCode::Runtime, message, span)
    }

    fn error_with_code(&self, code: RuntimeErrorCode, message: &str, span: Span) -> RuntimeError {
        RuntimeError { message: message.to_owned(), code: code.as_str().to_owned(), span }
    }

    fn map_ai_error(&self, error: AiError, span: Span) -> RuntimeError {
        let code = match error.code.as_str() {
            "AI_UNAVAILABLE" => RuntimeErrorCode::AiUnavailable,
            "AI_INVALID_REQUEST" => RuntimeErrorCode::AiInvalidRequest,
            _ => RuntimeErrorCode::AiProviderFailure,
        };
        self.error_with_code(code, &error.message, span)
    }

    fn call_ai(&self, module: &str, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        let capability = self.ai_registry.capability();
        match (module, name) {
            ("text", "is_available") => {
                if !args.is_empty() { return Err(self.error("ai.text.is_available() expects no arguments", span)); }
                Ok(Value::Boolean(capability.available))
            }
            ("text", "provider") => {
                if !args.is_empty() { return Err(self.error("ai.text.provider() expects no arguments", span)); }
                Ok(Value::String(capability.provider))
            }
            ("text", "models") => {
                if !args.is_empty() { return Err(self.error("ai.text.models() expects no arguments", span)); }
                Ok(Value::List(Rc::new(RefCell::new(capability.models.into_iter().map(Value::String).collect()))))
            }
            ("text", "generate") => {
                if !(1..=2).contains(&args.len()) {
                    return Err(self.error("ai.text.generate(prompt, options={}) expects a prompt and optional options dictionary", span));
                }
                let Value::String(prompt) = &args[0] else {
                    return Err(self.error("ai.text.generate() prompt must be a string", span));
                };
                let mut model = None;
                let mut max_tokens = None;
                let mut temperature = None;
                if let Some(options) = args.get(1) {
                    let Value::Dict(options) = options else {
                        return Err(self.error("ai.text.generate() options must be a dictionary", span));
                    };
                    for (key, value) in options.borrow().iter() {
                        match (key.as_str(), value) {
                            ("model", Value::String(value)) => model = Some(value.clone()),
                            ("max_tokens", Value::Integer(value)) => {
                                max_tokens = Some(u32::try_from(*value).map_err(|_| self.error_with_code(
                                    RuntimeErrorCode::AiInvalidRequest, "max_tokens must be a positive 32-bit integer", span
                                ))?);
                            }
                            ("temperature", Value::Float(value)) => temperature = Some(*value),
                            ("temperature", Value::Integer(value)) => temperature = Some(*value as f64),
                            ("model" | "max_tokens" | "temperature", _) => {
                                return Err(self.error_with_code(RuntimeErrorCode::AiInvalidRequest, &format!("invalid value for AI option '{key}'"), span));
                            }
                            _ => return Err(self.error_with_code(RuntimeErrorCode::AiInvalidRequest, &format!("unknown AI option '{key}'"), span)),
                        }
                    }
                }
                let request = AiGenerationRequest { prompt: prompt.clone(), model, max_tokens, temperature };
                let response = self.ai_registry.generate_text(&request).map_err(|error| self.map_ai_error(error, span))?;
                let mut fields = HashMap::new();
                fields.insert("text".into(), Value::String(response.text));
                fields.insert("provider".into(), Value::String(response.provider));
                fields.insert("model".into(), Value::String(response.model));
                fields.insert("input_tokens".into(), response.input_tokens.map(|value| Value::Integer(value as i64)).unwrap_or(Value::Nil));
                fields.insert("output_tokens".into(), response.output_tokens.map(|value| Value::Integer(value as i64)).unwrap_or(Value::Nil));
                fields.insert("finish_reason".into(), response.finish_reason.map(Value::String).unwrap_or(Value::Nil));
                Ok(Value::Dict(Rc::new(RefCell::new(fields))))
            }
            ("embeddings", "is_available") => {
                if !args.is_empty() { return Err(self.error("ai.embeddings.is_available() expects no arguments", span)); }
                Ok(Value::Boolean(capability.available && capability.supports_embeddings))
            }
            ("embeddings", "create") => {
                if !(1..=2).contains(&args.len()) {
                    return Err(self.error("ai.embeddings.create(text, model?) expects text and an optional model", span));
                }
                let Value::String(text) = &args[0] else {
                    return Err(self.error("ai.embeddings.create() text must be a string", span));
                };
                let model = match args.get(1) {
                    None => None,
                    Some(Value::String(value)) => Some(value.as_str()),
                    Some(_) => return Err(self.error("ai.embeddings.create() model must be a string", span)),
                };
                let values = self.ai_registry.create_embedding(text, model)
                    .map_err(|error| self.map_ai_error(error, span))?;
                Ok(Value::List(Rc::new(RefCell::new(values.into_iter().map(|value| Value::Float(value as f64)).collect()))))
            }
            _ => Err(self.error(&format!("unknown AI function ai.{module}.{name}"), span)),
        }
    }

    fn call_net(&self, module: &str, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        match (module, name) {
            ("dns", "resolve") => {
                if args.len() != 2 { return Err(self.error("net.dns.resolve() expects a host string and port integer", span)); }
                let Value::String(host) = &args[0] else { return Err(self.error("net.dns.resolve() host must be a string", span)); };
                let Value::Integer(port) = &args[1] else { return Err(self.error("net.dns.resolve() port must be an integer", span)); };
                if host.is_empty() || !(1..=65535).contains(port) {
                    return Err(self.error("net.dns.resolve() requires a non-empty host and port between 1 and 65535", span));
                }
                let addresses = (host.as_str(), *port as u16).to_socket_addrs()
                    .map_err(|error| self.error_with_code(RuntimeErrorCode::Network, &format!("DNS resolution failed for '{host}': {error}"), span))?;
                let mut values = addresses.map(|address| address.to_string()).collect::<Vec<_>>();
                values.sort();
                values.dedup();
                if values.is_empty() {
                    return Err(self.error_with_code(RuntimeErrorCode::Network, &format!("DNS resolution returned no addresses for '{host}'"), span));
                }
                Ok(Value::List(Rc::new(RefCell::new(values.into_iter().map(Value::String).collect()))))
            }
            ("tcp", "request") => {
                if args.len() != 3 { return Err(self.error("net.tcp.request() expects address, request text, and timeout milliseconds", span)); }
                let Value::String(address) = &args[0] else { return Err(self.error("net.tcp.request() address must be a string", span)); };
                let Value::String(request) = &args[1] else { return Err(self.error("net.tcp.request() request must be a string", span)); };
                let Value::Integer(timeout_ms) = &args[2] else { return Err(self.error("net.tcp.request() timeout must be an integer", span)); };
                if address.is_empty() || !(1..=60_000).contains(timeout_ms) {
                    return Err(self.error("net.tcp.request() requires a non-empty address and timeout between 1 and 60000 milliseconds", span));
                }
                let timeout = Duration::from_millis(*timeout_ms as u64);
                let addresses = address.to_socket_addrs().map_err(|error| {
                    self.error_with_code(RuntimeErrorCode::Network, &format!("cannot resolve TCP address '{address}': {error}"), span)
                })?.collect::<Vec<_>>();
                if addresses.is_empty() {
                    return Err(self.error_with_code(RuntimeErrorCode::Network, &format!("TCP address '{address}' resolved to no endpoints"), span));
                }
                let mut last_error = None;
                for endpoint in addresses {
                    let mut stream = match TcpStream::connect_timeout(&endpoint, timeout) {
                        Ok(stream) => stream,
                        Err(error) => { last_error = Some(error); continue; }
                    };
                    stream.set_read_timeout(Some(timeout)).map_err(|error| self.error_with_code(RuntimeErrorCode::Network, &format!("cannot set TCP read timeout: {error}"), span))?;
                    stream.set_write_timeout(Some(timeout)).map_err(|error| self.error_with_code(RuntimeErrorCode::Network, &format!("cannot set TCP write timeout: {error}"), span))?;
                    stream.set_nodelay(true).ok();
                    stream.write_all(request.as_bytes()).map_err(|error| {
                        let code = if error.kind() == io::ErrorKind::TimedOut { RuntimeErrorCode::NetworkTimeout } else { RuntimeErrorCode::Network };
                        self.error_with_code(code, &format!("TCP request write failed: {error}"), span)
                    })?;
                    stream.shutdown(std::net::Shutdown::Write).map_err(|error| self.error_with_code(RuntimeErrorCode::Network, &format!("TCP request shutdown failed: {error}"), span))?;
                    const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
                    let mut response = Vec::new();
                    stream.take(MAX_RESPONSE_BYTES + 1).read_to_end(&mut response).map_err(|error| {
                        let code = if error.kind() == io::ErrorKind::TimedOut || error.kind() == io::ErrorKind::WouldBlock {
                            RuntimeErrorCode::NetworkTimeout
                        } else { RuntimeErrorCode::Network };
                        self.error_with_code(code, &format!("TCP response read failed: {error}"), span)
                    })?;
                    if response.len() as u64 > MAX_RESPONSE_BYTES {
                        return Err(self.error_with_code(RuntimeErrorCode::Network, "TCP response exceeds the 8 MiB safety limit", span));
                    }
                    return String::from_utf8(response).map(Value::String).map_err(|error| {
                        self.error_with_code(RuntimeErrorCode::Network, &format!("TCP response is not valid UTF-8: {error}"), span)
                    });
                }
                let timed_out = last_error.as_ref().is_some_and(|error| error.kind() == io::ErrorKind::TimedOut);
                let error = last_error.as_ref().map(ToString::to_string).unwrap_or_else(|| "no connection endpoint succeeded".into());
                let code = if timed_out { RuntimeErrorCode::NetworkTimeout } else { RuntimeErrorCode::Network };
                Err(self.error_with_code(code, &format!("TCP connection to '{address}' failed: {error}"), span))
            }
            _ => Err(self.error(&format!("unknown network function net.{module}.{name}"), span)),
        }
    }

    fn call_web(&self, module: &str, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        match (module, name) {
            ("http", "get") | ("http", "post") => {
                let is_post = name == "post";
                let expected_min = if is_post { 2 } else { 1 };
                let expected_max = if is_post { 4 } else { 3 };
                if args.len() < expected_min || args.len() > expected_max {
                    let signature = if is_post {
                        "web.http.post() expects a URL, UTF-8 body, optional timeout milliseconds, and optional headers dictionary"
                    } else {
                        "web.http.get() expects a URL, optional timeout milliseconds, and optional headers dictionary"
                    };
                    return Err(self.error(signature, span));
                }
                let Value::String(initial_url) = &args[0] else {
                    return Err(self.error("HTTP URL must be a string", span));
                };
                let mut method = if is_post { "POST" } else { "GET" };
                let mut body = if is_post {
                    let Value::String(body) = &args[1] else {
                        return Err(self.error("web.http.post() body must be a string", span));
                    };
                    body.clone()
                } else { String::new() };
                let timeout_index = if is_post { 2 } else { 1 };
                let (timeout_ms, headers_index) = match args.get(timeout_index) {
                    None => (10_000, timeout_index + 1),
                    Some(Value::Integer(value)) => (*value, timeout_index + 1),
                    Some(Value::Dict(_)) => {
                        if args.len() != timeout_index + 1 {
                            return Err(self.error("unexpected argument after HTTP headers dictionary", span));
                        }
                        (10_000, timeout_index)
                    }
                    Some(_) => return Err(self.error("HTTP timeout must be an integer or headers must be a dictionary", span)),
                };
                if !(1..=60_000).contains(&timeout_ms) {
                    return Err(self.error("HTTP timeout must be between 1 and 60000 milliseconds", span));
                }
                let mut custom_headers: HashMap<String, (String, String)> = HashMap::new();
                if let Some(value) = args.get(headers_index) {
                    let Value::Dict(entries) = value else {
                        return Err(self.error("HTTP headers must be a dictionary of string names to string values", span));
                    };
                    for (raw_name, raw_value) in entries.borrow().iter() {
                        let Value::String(header_value) = raw_value else {
                            return Err(self.error("HTTP header values must be strings", span));
                        };
                        if raw_name.is_empty() || !raw_name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~".contains(&byte) || byte == 0x60
                        }) {
                            return Err(self.error("HTTP header name is invalid", span));
                        }
                        if header_value.bytes().any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f) {
                            return Err(self.error("HTTP header value contains a forbidden control character", span));
                        }
                        let normalized = raw_name.to_ascii_lowercase();
                        if matches!(normalized.as_str(), "host" | "content-length" | "transfer-encoding" | "connection" | "user-agent" | "accept") {
                            return Err(self.error(&format!("HTTP header '{raw_name}' is managed by the Mosh runtime"), span));
                        }
                        if custom_headers.contains_key(&normalized) {
                            return Err(self.error(&format!("duplicate HTTP request header '{raw_name}' (header names are case-insensitive)"), span));
                        }
                        custom_headers.insert(normalized, (raw_name.clone(), header_value.clone()));
                    }
                }
                let timeout = Duration::from_millis(timeout_ms as u64);
                let mut url = initial_url.clone();
                let (initial_host, initial_port, _, _, initial_tls) = parse_http_url(&url)
                    .map_err(|message| self.error_with_code(RuntimeErrorCode::Network, &message, span))?;
                for redirect_count in 0..=5 {
                    let (host, port, host_header, target, use_tls) = parse_http_url(&url)
                        .map_err(|message| self.error_with_code(RuntimeErrorCode::Network, &message, span))?;
                    let same_origin = host.eq_ignore_ascii_case(&initial_host) && port == initial_port && use_tls == initial_tls;
                    let mut request = format!(
                        "{method} {target} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: Mosh/0.1\r\nAccept: */*\r\nConnection: close\r\n"
                    );
                    if method == "POST" {
                        if !custom_headers.contains_key("content-type") {
                            request.push_str("Content-Type: text/plain; charset=utf-8\r\n");
                        }
                        request.push_str(&format!("Content-Length: {}\r\n", body.as_bytes().len()));
                    }
                    let mut header_names: Vec<_> = custom_headers.keys().collect();
                    header_names.sort();
                    for key in header_names {
                        if !same_origin && matches!(key.as_str(), "authorization" | "cookie" | "proxy-authorization") {
                            continue;
                        }
                        let (display_name, value) = &custom_headers[key];
                        request.push_str(display_name);
                        request.push_str(": ");
                        request.push_str(value);
                        request.push_str("\r\n");
                    }
                    request.push_str("\r\n");
                    request.push_str(&body);
                    let response = if use_tls {
                        tls_http_request(&host, port, &request, timeout)
                            .map_err(|message| self.error_with_code(RuntimeErrorCode::Network, &message, span))?
                    } else {
                        let response = self.call_net("tcp", "request", vec![
                            Value::String(format!("{host}:{port}")),
                            Value::String(request),
                            Value::Integer(timeout_ms),
                        ], span)?;
                        let Value::String(response) = response else {
                            return Err(self.error("HTTP transport returned a non-text response", span));
                        };
                        response
                    };
                    let parsed = parse_http_response(&response)
                        .map_err(|message| self.error_with_code(RuntimeErrorCode::Network, &message, span))?;
                    let redirect = if let Value::Dict(result) = &parsed {
                        let result = result.borrow();
                        let status = match result.get("status") { Some(Value::Integer(status)) => *status, _ => 0 };
                        let location = match result.get("headers") {
                            Some(Value::Dict(headers)) => match headers.borrow().get("location") {
                                Some(Value::String(location)) => Some(location.clone()),
                                _ => None,
                            },
                            _ => None,
                        };
                        if matches!(status, 301 | 302 | 303 | 307 | 308) { Some((status, location)) } else { None }
                    } else { None };
                    if let Some((status, Some(location))) = redirect {
                        if redirect_count == 5 {
                            return Err(self.error_with_code(RuntimeErrorCode::Network, "HTTP redirect limit exceeded (maximum 5)", span));
                        }
                        if method == "POST" && matches!(status, 301 | 302 | 303) {
                            method = "GET";
                            body.clear();
                        }
                        url = resolve_http_redirect(&url, &location)
                            .map_err(|message| self.error_with_code(RuntimeErrorCode::Network, &message, span))?;
                        continue;
                    }
                    return Ok(parsed);
                }
                Err(self.error_with_code(RuntimeErrorCode::Network, "HTTP redirect limit exceeded (maximum 5)", span))
            }
            _ => Err(self.error(&format!("unknown web function web.{module}.{name}"), span)),
        }
    }

    fn call_stats(&self, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        if args.len() != 1 {
            return Err(self.error(&format!("std.stats.{name}() expects exactly one list or tuple"), span));
        }
        let values: Vec<f64> = match &args[0] {
            Value::List(items) => items.borrow().iter().map(|value| match value {
                Value::Integer(number) => Ok(*number as f64),
                Value::Float(number) if number.is_finite() => Ok(*number),
                Value::Float(_) => Err(self.error("statistics input must contain only finite numbers", span)),
                _ => Err(self.error("statistics input must contain only numbers", span)),
            }).collect::<Result<_, _>>()?,
            Value::Tuple(items) => items.iter().map(|value| match value {
                Value::Integer(number) => Ok(*number as f64),
                Value::Float(number) if number.is_finite() => Ok(*number),
                Value::Float(_) => Err(self.error("statistics input must contain only finite numbers", span)),
                _ => Err(self.error("statistics input must contain only numbers", span)),
            }).collect::<Result<_, _>>()?,
            _ => return Err(self.error("statistics input must be a list or tuple", span)),
        };
        if values.is_empty() {
            return Err(self.error("statistics input must not be empty", span));
        }
        let count = values.len() as f64;
        // Divide before summing so a valid mean of large finite inputs does not
        // overflow merely because their unscaled sum would overflow.
        let mean = values.iter().map(|value| value / count).sum::<f64>();
        let result = match name {
            "mean" => mean,
            "median" => {
                let mut sorted = values.clone();
                sorted.sort_by(f64::total_cmp);
                let middle = sorted.len() / 2;
                if sorted.len() % 2 == 0 {
                    sorted[middle - 1] / 2.0 + sorted[middle] / 2.0
                } else {
                    sorted[middle]
                }
            }
            "variance" => values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / values.len() as f64,
            "standard_deviation" => (values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / values.len() as f64).sqrt(),
            _ => return Err(self.error(&format!("unknown statistics function '{name}'"), span)),
        };
        if !result.is_finite() {
            return Err(self.error("statistics result overflowed the finite numeric range", span));
        }
        Ok(Value::Float(result))
    }

    fn call_std(&mut self, module: &str, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        match module {
            // Namespaced modules reuse the same tested implementations as the
            // corresponding top-level built-ins.
            "strings" | "collections" | "math" => {
                let builtin = match (module, name) {
                    ("strings", "upper" | "lower" | "trim" | "trim_start" | "trim_end" | "contains" | "starts_with" | "ends_with" | "replace" | "split" | "join") => name,
                    ("collections", "len" | "push" | "pop" | "keys" | "has_key" | "remove" | "values" | "sorted" | "reverse" | "range" | "sum") => name,
                    ("math", "abs" | "sqrt" | "floor" | "ceil" | "round" | "pow" | "min" | "max") => name,
                    _ => return Err(self.error(&format!("unknown standard function std.{module}.{name}"), span)),
                };
                self.call(builtin, args.into_iter().map(RuntimeArgument::Value).collect(), span)
            }
            "stats" => self.call_stats(name, args, span),
            _ => self.call_std_io(module, name, args, span),
        }
    }

    fn sandboxed_file_path(&self, raw: &str, span: Span) -> Result<PathBuf, RuntimeError> {
        let path = Path::new(raw);
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path.components().any(|component| matches!(component, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
        {
            return Err(self.error("std.files paths must be non-empty relative paths that do not escape the filesystem sandbox", span));
        }
        Ok(path.to_path_buf())
    }

    fn call_std_io(&self, module: &str, name: &str, args: Vec<Value>, span: Span) -> Result<Value, RuntimeError> {
        match (module, name) {
            ("json", "encode" | "stringify") => {
                if args.len() != 1 { return Err(self.error("std.json.encode() expects exactly one value", span)); }
                let json = value_to_json(&args[0], 0).map_err(|e| self.error_with_code(RuntimeErrorCode::Json, &format!("JSON encode error: {e}"), span))?;
                serde_json::to_string(&json).map(Value::String).map_err(|e| self.error(&format!("JSON encode error: {e}"), span))
            }
            ("json", "decode" | "parse") => {
                if args.len() != 1 { return Err(self.error("std.json.decode() expects exactly one JSON string", span)); }
                let Value::String(source) = &args[0] else { return Err(self.error("std.json.decode() input must be a string", span)); };
                let json: serde_json::Value = serde_json::from_str(source).map_err(|e| self.error_with_code(RuntimeErrorCode::Json, &format!("JSON decode error: {e}"), span))?;
                json_to_value(json).map_err(|e| self.error(&format!("JSON decode error: {e}"), span))
            }
            ("time", "now" | "unix_seconds" | "unix_millis") => {
                if !args.is_empty() { return Err(self.error(&format!("std.time.{name}() expects no arguments"), span)); }
                let duration = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| self.error(&format!("system clock error: {e}"), span))?;
                match name {
                    "now" => Ok(Value::String(format_utc(duration.as_secs() as i64))),
                    "unix_seconds" => Ok(Value::Integer(duration.as_secs() as i64)),
                    _ => i64::try_from(duration.as_millis()).map(Value::Integer).map_err(|_| self.error("system timestamp exceeds integer range", span)),
                }
            }
            ("time", "sleep_ms") => {
                if args.len() != 1 { return Err(self.error("std.time.sleep_ms() expects one integer duration", span)); }
                let Value::Integer(ms) = args[0] else { return Err(self.error("std.time.sleep_ms() duration must be an integer", span)); };
                if !(0..=60_000).contains(&ms) { return Err(self.error("std.time.sleep_ms() duration must be between 0 and 60000", span)); }
                std::thread::sleep(std::time::Duration::from_millis(ms as u64)); Ok(Value::Nil)
            }
            ("env", "get") => {
                if !(1..=2).contains(&args.len()) { return Err(self.error("std.env.get() expects a name and optional default", span)); }
                let Value::String(key) = &args[0] else { return Err(self.error("std.env.get() name must be a string", span)); };
                match std::env::var(key) {
                    Ok(value) => Ok(Value::String(value)),
                    Err(std::env::VarError::NotPresent) => Ok(args.get(1).cloned().unwrap_or(Value::Nil)),
                    Err(std::env::VarError::NotUnicode(_)) => Err(self.error("environment variable is not valid Unicode", span)),
                }
            }
            ("env", "has") => {
                if args.len() != 1 { return Err(self.error("std.env.has() expects one name", span)); }
                let Value::String(key) = &args[0] else { return Err(self.error("std.env.has() name must be a string", span)); };
                Ok(Value::Boolean(std::env::var_os(key).is_some()))
            }
            ("env", "args") => {
                if !args.is_empty() { return Err(self.error("std.env.args() expects no arguments", span)); }
                Ok(Value::List(Rc::new(RefCell::new(std::env::args().skip(1).map(Value::String).collect()))))
            }
            ("env", "current_exe") => {
                if !args.is_empty() { return Err(self.error("std.env.current_exe() expects no arguments", span)); }
                std::env::current_exe().map(|path| Value::String(path.to_string_lossy().into_owned()))
                    .map_err(|error| self.error(&format!("cannot determine current executable: {error}"), span))
            }
            ("paths", "join") => {
                if args.len() != 2 { return Err(self.error("std.paths.join() expects exactly two path strings", span)); }
                let (Value::String(left), Value::String(right)) = (&args[0], &args[1]) else { return Err(self.error("std.paths.join() arguments must be strings", span)); };
                Ok(Value::String(Path::new(left).join(right).to_string_lossy().into_owned()))
            }
            ("paths", "file_name" | "extension" | "stem" | "parent" | "is_absolute" | "is_file" | "is_dir") => {
                if args.len() != 1 { return Err(self.error(&format!("std.paths.{name}() expects exactly one path string"), span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error(&format!("std.paths.{name}() path must be a string"), span)); };
                let path = Path::new(raw);
                match name {
                    "file_name" => Ok(path.file_name().map(|v| Value::String(v.to_string_lossy().into_owned())).unwrap_or(Value::Nil)),
                    "extension" => Ok(path.extension().map(|v| Value::String(v.to_string_lossy().into_owned())).unwrap_or(Value::Nil)),
                    "stem" => Ok(path.file_stem().map(|v| Value::String(v.to_string_lossy().into_owned())).unwrap_or(Value::Nil)),
                    "parent" => Ok(path.parent().map(|v| Value::String(v.to_string_lossy().into_owned())).unwrap_or(Value::Nil)),
                    "is_absolute" => Ok(Value::Boolean(path.is_absolute())),
                    "is_file" | "is_dir" => {
                        let sandbox_path = self.sandboxed_file_path(raw, span)?;
                        let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                            .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                        match dir.metadata(&sandbox_path) {
                            Ok(metadata) if name == "is_file" => Ok(Value::Boolean(metadata.is_file())),
                            Ok(metadata) => Ok(Value::Boolean(metadata.is_dir())),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Boolean(false)),
                            Err(error) => Err(self.error(&format!("cannot inspect path '{}': {error}", raw), span)),
                        }
                    }
                    _ => unreachable!("path operation is covered by the match"),
                }
            }
            ("files", "read_text") => {
                if args.len() != 1 { return Err(self.error("std.files.read_text() expects one path", span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error("std.files.read_text() path must be a string", span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                dir.read_to_string(&path).map(Value::String).map_err(|e| self.error(&format!("cannot read text file '{}': {e}", raw), span))
            }
            ("files", "write_text" | "append_text") => {
                if args.len() != 2 { return Err(self.error(&format!("std.files.{name}() expects a path and text"), span)); }
                let (Value::String(raw), Value::String(contents)) = (&args[0], &args[1]) else { return Err(self.error(&format!("std.files.{name}() arguments must both be strings"), span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let result = if name == "write_text" {
                    dir.write(&path, contents.as_bytes())
                } else {
                    let mut options = cap_std::fs::OpenOptions::new();
                    options.write(true).append(true).create(true);
                    dir.open_with(&path, &options).and_then(|mut file| file.write_all(contents.as_bytes()))
                };
                result.map(|_| Value::Nil).map_err(|e| self.error(&format!("cannot {name} '{}': {e}", raw), span))
            }
            ("files", "exists" | "is_file" | "is_dir") => {
                if args.len() != 1 { return Err(self.error(&format!("std.files.{name}() expects one path"), span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error(&format!("std.files.{name}() path must be a string"), span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let result = match dir.metadata(&path) {
                    Ok(metadata) => match name { "exists" => true, "is_file" => metadata.is_file(), _ => metadata.is_dir() },
                    Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                    Err(error) => return Err(self.error(&format!("cannot inspect '{}': {error}", raw), span)),
                };
                Ok(Value::Boolean(result))
            }
            ("files", "file_size") => {
                if args.len() != 1 { return Err(self.error("std.files.file_size() expects one path", span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error("std.files.file_size() path must be a string", span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                dir.metadata(&path).map(|m| Value::Integer(m.len().min(i64::MAX as u64) as i64)).map_err(|e| self.error(&format!("cannot inspect file '{}': {e}", raw), span))
            }
            ("files", "create_dir") => {
                if args.len() != 1 { return Err(self.error("std.files.create_dir() expects one path", span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error("std.files.create_dir() path must be a string", span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                dir.create_dir_all(&path).map(|_| Value::Nil).map_err(|e| self.error(&format!("cannot create directory '{}': {e}", raw), span))
            }
            ("files", "list_dir") => {
                if args.len() != 1 { return Err(self.error("std.files.list_dir() expects one directory path", span)); }
                let Value::String(raw) = &args[0] else { return Err(self.error("std.files.list_dir() path must be a string", span)); };
                let path = self.sandboxed_file_path(raw, span)?;
                let dir = cap_std::fs::Dir::open_ambient_dir(&self.fs_root, cap_std::ambient_authority())
                    .map_err(|e| self.error(&format!("cannot open filesystem sandbox: {e}"), span))?;
                let entries = dir.read_dir(&path).map_err(|e| self.error(&format!("cannot list directory '{}': {e}", raw), span))?;
                let mut names = entries.map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()).map_err(|e| self.error(&format!("cannot read directory entry: {e}"), span))).collect::<Result<Vec<_>, _>>()?;
                names.sort();
                Ok(Value::List(Rc::new(RefCell::new(names.into_iter().map(Value::String).collect()))))
            }
            _ => Err(self.error(&format!("unknown standard function std.{module}.{name}"), span)),
        }
    }
}


fn resolve_http_redirect(base_url: &str, location: &str) -> Result<String, String> {
    let location = location.trim();
    if location.is_empty() || location.chars().any(|character| character.is_ascii_control() || character.is_ascii_whitespace()) {
        return Err("HTTP redirect contains an invalid Location value".into());
    }
    let (base_host, _base_port, base_host_header, base_target, use_tls) = parse_http_url(base_url)?;
    let scheme = if use_tls { "https" } else { "http" };
    let origin = format!("{scheme}://{base_host_header}");
    let location = location.split('#').next().unwrap_or("");
    if location.starts_with("http://") || location.starts_with("https://") {
        parse_http_url(location)?;
        return Ok(location.to_owned());
    }
    if location.starts_with("//") {
        let absolute = format!("{scheme}:{location}");
        parse_http_url(&absolute)?;
        return Ok(absolute);
    }
    let base_path = base_target.split('?').next().unwrap_or("/");
    let target = if location.starts_with('/') {
        location.to_owned()
    } else if location.starts_with('?') {
        format!("{base_path}{location}")
    } else {
        let directory = base_path.rsplit_once('/').map(|(directory, _)| directory).unwrap_or("");
        format!("{directory}/{location}")
    };
    let (path, query) = target.split_once('?').map(|(path, query)| (path, Some(query))).unwrap_or((&target, None));
    let trailing_slash = path.ends_with('/');
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => { segments.pop(); }
            value => segments.push(value),
        }
    }
    let mut normalized = format!("/{}", segments.join("/"));
    if trailing_slash && !normalized.ends_with('/') { normalized.push('/'); }
    if let Some(query) = query { normalized.push('?'); normalized.push_str(query); }
    let absolute = format!("{origin}{normalized}");
    let _ = base_host;
    parse_http_url(&absolute)?;
    Ok(absolute)
}

fn parse_http_url(url: &str) -> Result<(String, u16, String, String, bool), String> {
    let (rest, use_tls) = if let Some(rest) = url.strip_prefix("http://") {
        (rest, false)
    } else if let Some(rest) = url.strip_prefix("https://") {
        (rest, true)
    } else {
        return Err("web.http.get() requires an http:// or https:// URL".into());
    };
    let authority_end = rest.find(|character| character == '/' || character == '?' || character == '#').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty()
        || authority.contains('@')
        || !authority.is_ascii()
        || authority.chars().any(|character| character.is_ascii_whitespace() || character.is_ascii_control())
    {
        return Err("HTTP URL contains an invalid authority".into());
    }
    let (host, port) = if authority.starts_with('[') {
        let close = authority.find(']').ok_or("HTTP URL has an unterminated IPv6 host")?;
        let literal = &authority[1..close];
        literal.parse::<std::net::Ipv6Addr>().map_err(|_| "HTTP URL contains an invalid IPv6 host")?;
        let suffix = &authority[close + 1..];
        let port = if suffix.is_empty() { if use_tls { 443 } else { 80 } } else {
            suffix.strip_prefix(':').ok_or("HTTP URL has an invalid IPv6 port")?
                .parse::<u16>().map_err(|_| "HTTP URL port is invalid")?
        };
        (authority[..=close].to_owned(), port)
    } else {
        if authority.matches(':').count() > 1 {
            return Err("IPv6 addresses in HTTP URLs must be enclosed in brackets".into());
        }
        let (host, port) = if let Some((host, raw_port)) = authority.rsplit_once(':') {
            if raw_port.is_empty() || !raw_port.chars().all(|character| character.is_ascii_digit()) {
                return Err("HTTP URL port is invalid".into());
            }
            (host, raw_port.parse::<u16>().map_err(|_| "HTTP URL port is invalid")?)
        } else {
            (authority, if use_tls { 443 } else { 80 })
        };
        if host.is_empty()
            || !host.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-'))
            || host.split('.').any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
        {
            return Err("HTTP URL contains an invalid host name".into());
        }
        (host.to_owned(), port)
    };
    if port == 0 {
        return Err("HTTP URL requires a port between 1 and 65535".into());
    }
    let suffix = &rest[authority_end..];
    let suffix = suffix.split('#').next().unwrap_or("");
    let target = if suffix.is_empty() { "/".to_owned() }
        else if suffix.starts_with('?') { format!("/{suffix}") }
        else { suffix.to_owned() };
    if target.chars().any(|character| character.is_ascii_control() || character.is_ascii_whitespace()) {
        return Err("HTTP request target contains invalid whitespace or control characters".into());
    }
    let default_port = if use_tls { 443 } else { 80 };
    let host_header = if port == default_port { host.clone() } else { format!("{host}:{port}") };
    Ok((host, port, host_header, target, use_tls))
}

fn tls_http_request(host: &str, port: u16, request: &str, timeout: Duration) -> Result<String, String> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    tls_http_request_with_roots(host, port, request, timeout, roots)
}

fn tls_http_request_with_roots(
    host: &str,
    port: u16,
    request: &str,
    timeout: Duration,
    roots: rustls::RootCertStore,
) -> Result<String, String> {
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, StreamOwned};
    let server_host = host.strip_prefix('[').and_then(|value| value.strip_suffix(']')).unwrap_or(host);
    let server_name = if let Ok(address) = server_host.parse::<std::net::IpAddr>() {
        ServerName::IpAddress(address.into())
    } else {
        ServerName::try_from(server_host.to_owned()).map_err(|error| format!("invalid TLS server name: {error}"))?
    };
    let config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    let addresses = (server_host, port).to_socket_addrs()
        .map_err(|error| format!("cannot resolve HTTPS host '{server_host}': {error}"))?
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        return Err(format!("HTTPS host '{server_host}' resolved to no endpoints"));
    }
    let mut last_error = None;
    for endpoint in addresses {
        let stream = match TcpStream::connect_timeout(&endpoint, timeout) {
            Ok(stream) => stream,
            Err(error) => { last_error = Some(error); continue; }
        };
        stream.set_read_timeout(Some(timeout)).map_err(|error| format!("cannot set TLS read timeout: {error}"))?;
        stream.set_write_timeout(Some(timeout)).map_err(|error| format!("cannot set TLS write timeout: {error}"))?;
        let connection = ClientConnection::new(Arc::new(config.clone()), server_name.clone())
            .map_err(|error| format!("TLS connection setup failed: {error}"))?;
        let mut tls = StreamOwned::new(connection, stream);
        tls.write_all(request.as_bytes()).map_err(|error| format!("HTTPS request write failed: {error}"))?;
        tls.flush().map_err(|error| format!("HTTPS request flush failed: {error}"))?;
        let mut response = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match tls.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if response.len().saturating_add(count) > 8 * 1024 * 1024 {
                        return Err("HTTPS response exceeds the 8 MiB safety limit".into());
                    }
                    response.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(format!("HTTPS response read failed: {error}")),
            }
        }
        return String::from_utf8(response).map_err(|error| format!("HTTPS response is not valid UTF-8: {error}"));
    }
    let error = last_error.map(|error| error.to_string()).unwrap_or_else(|| "no HTTPS endpoint succeeded".into());
    Err(format!("HTTPS connection to '{server_host}:{port}' failed: {error}"))
}

fn decode_chunked_body(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut cursor = 0;
    loop {
        let line_end = body[cursor..].windows(2).position(|window| window == b"\r\n")
            .ok_or("malformed chunked HTTP body: missing chunk-size line ending")? + cursor;
        let size_text = std::str::from_utf8(&body[cursor..line_end]).map_err(|_| "malformed chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "malformed chunk size")?;
        cursor = line_end + 2;
        if size == 0 {
            if body[cursor..].starts_with(b"\r\n") {
                if cursor + 2 != body.len() {
                    return Err("unexpected bytes after final chunk".into());
                }
                return Ok(output);
            }
            let trailer_length = body[cursor..].windows(4).position(|window| window == b"\r\n\r\n")
                .ok_or("malformed chunked HTTP body: unterminated trailer section")?;
            let trailer_end = cursor.checked_add(trailer_length).ok_or("chunked HTTP trailer length overflow")?;
            let trailers = std::str::from_utf8(&body[cursor..trailer_end]).map_err(|_| "malformed chunked HTTP trailer encoding")?;
            for line in trailers.split("\r\n") {
                if line.split_once(':').is_none_or(|(name, _)| name.trim().is_empty()) {
                    return Err("malformed chunked HTTP trailer field".into());
                }
            }
            if trailer_end + 4 != body.len() {
                return Err("unexpected bytes after final chunk".into());
            }
            return Ok(output);
        }
        let end = cursor.checked_add(size).ok_or("chunked HTTP body size overflow")?;
        let framed_end = end.checked_add(2).ok_or("chunked HTTP body framing overflow")?;
        if framed_end > body.len() || &body[end..framed_end] != b"\r\n" {
            return Err("truncated chunked HTTP body".into());
        }
        output.extend_from_slice(&body[cursor..end]);
        if output.len() > 8 * 1024 * 1024 { return Err("HTTP body exceeds the 8 MiB safety limit".into()); }
        cursor = framed_end;
    }
}

fn parse_http_response(response: &str) -> Result<Value, String> {
    let (head, raw_body) = response.split_once("\r\n\r\n")
        .or_else(|| response.split_once("\n\n"))
        .ok_or("malformed HTTP response: missing header terminator")?;
    let mut lines = head.lines();
    let status_line = lines.next().ok_or("malformed HTTP response: missing status line")?;
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts.next().unwrap_or("");
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err("unsupported HTTP response version".into());
    }
    let status_text = status_parts.next().ok_or("malformed HTTP response: missing status code")?;
    if status_text.len() != 3 || !status_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("malformed HTTP response status code".into());
    }
    let status = status_text.parse::<i64>().map_err(|_| "malformed HTTP response status code")?;
    if !(100..=599).contains(&status) { return Err("HTTP response status code is out of range".into()); }
    let mut headers = HashMap::new();
    for line in lines {
        let (raw_name, raw_value) = line.split_once(':').ok_or("malformed HTTP response header")?;
        if raw_name.is_empty() || !raw_name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~".contains(&byte) || byte == 0x60
        }) {
            return Err("malformed HTTP response header name".into());
        }
        if raw_value.bytes().any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f) {
            return Err("malformed HTTP response header value".into());
        }
        let name = raw_name.to_ascii_lowercase();
        if headers.contains_key(&name) {
            return Err("duplicate HTTP response headers are not supported".into());
        }
        headers.insert(name, Value::String(raw_value.trim().to_owned()));
    }
    let has_transfer_encoding = headers.contains_key("transfer-encoding");
    let has_content_length = headers.contains_key("content-length");
    if has_transfer_encoding && has_content_length {
        return Err("HTTP response cannot contain both Transfer-Encoding and Content-Length".into());
    }
    let mut body = raw_body.as_bytes().to_vec();
    if let Some(Value::String(encoding)) = headers.get("transfer-encoding") {
        if !encoding.trim().eq_ignore_ascii_case("chunked") {
            return Err("unsupported HTTP Transfer-Encoding; only chunked is supported".into());
        }
        body = decode_chunked_body(&body)?;
    } else if let Some(Value::String(length)) = headers.get("content-length") {
        let length = length.parse::<usize>().map_err(|_| "invalid HTTP Content-Length header")?;
        if length > 8 * 1024 * 1024 { return Err("HTTP body exceeds the 8 MiB safety limit".into()); }
        if body.len() < length { return Err("truncated HTTP response body".into()); }
        if body.len() > length { return Err("HTTP response contains bytes beyond Content-Length".into()); }
        body.truncate(length);
    }
    let body = String::from_utf8(body).map_err(|_| "HTTP response body is not valid UTF-8")?;
    let mut result = HashMap::new();
    result.insert("status".into(), Value::Integer(status));
    result.insert("headers".into(), Value::Dict(Rc::new(RefCell::new(headers))));
    result.insert("body".into(), Value::String(body));
    Ok(Value::Dict(Rc::new(RefCell::new(result))))
}

fn value_to_json(value: &Value, depth: usize) -> Result<serde_json::Value, String> {
    use serde_json::Value as J;
    if depth > 128 { return Err("maximum nesting depth (128) exceeded".into()); }
    Ok(match value {
        Value::Nil => J::Null, Value::Boolean(v) => J::Bool(*v), Value::Integer(v) => J::Number((*v).into()),
        Value::Float(v) if v.is_finite() => J::Number(serde_json::Number::from_f64(*v).ok_or("non-finite number")?),
        Value::Float(_) => return Err("non-finite floats are not valid JSON".into()),
        Value::String(v) => J::String(v.clone()),
        Value::List(v) => J::Array(v.borrow().iter().map(|x| value_to_json(x, depth+1)).collect::<Result<_,_>>()?),
        Value::Tuple(v) => J::Array(v.iter().map(|x| value_to_json(x, depth+1)).collect::<Result<_,_>>()?),
        Value::Reference(_, _) => return Err("references cannot be serialized".into()),
        Value::Dict(v) => J::Object(v.borrow().iter().map(|(k,x)| Ok((k.clone(),value_to_json(x,depth+1)?))).collect::<Result<_,String>>()?),
        _ => return Err("runtime objects and functions cannot be encoded as JSON".into()),
    })
}
fn json_to_value(value: serde_json::Value) -> Result<Value,String> {
    use serde_json::Value as J;
    Ok(match value {
        J::Null => Value::Nil, J::Bool(v) => Value::Boolean(v),
        J::Number(v) => if let Some(i)=v.as_i64(){Value::Integer(i)}else{Value::Float(v.as_f64().ok_or("number out of range")?)},
        J::String(v)=>Value::String(v),
        J::Array(v)=>Value::List(Rc::new(RefCell::new(v.into_iter().map(json_to_value).collect::<Result<_,_>>()?))),
        J::Object(v)=>Value::Dict(Rc::new(RefCell::new(v.into_iter().map(|(k,x)|Ok((k,json_to_value(x)?))).collect::<Result<_,String>>()?))),
    })
}
fn format_utc(timestamp:i64)->String {
    let days=timestamp.div_euclid(86400); let sec=timestamp.rem_euclid(86400); let z=days+719468;
    let era=if z>=0{z}else{z-146096}/146097; let doe=z-era*146097;
    let yoe=(doe-doe/1460+doe/36524-doe/146096)/365; let mut year=yoe+era*400;
    let doy=doe-(365*yoe+yoe/4-yoe/100); let mp=(5*doy+2)/153;
    let day=doy-(153*mp+2)/5+1; let month=mp+if mp<10{3}else{-9};
    year+=if month<=2{1}else{0};
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",sec/3600,(sec%3600)/60,sec%60)
}

fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Function { span, .. } | Stmt::Let { span, .. } | Stmt::Return { span, .. }
        | Stmt::Raise { span, .. } | Stmt::Try { span, .. }
        | Stmt::If { span, .. } | Stmt::While { span, .. } | Stmt::For { span, .. }
        | Stmt::Assign { span, .. } | Stmt::Expression { span, .. }
        | Stmt::Import { span, .. } => *span,
    }
}

fn decode_string(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let quote = chars.next()?;
    if (quote != '"' && quote != '\'') || raw.chars().last()? != quote { return None; }
    let inner = &raw[quote.len_utf8()..raw.len() - quote.len_utf8()];
    let mut result = String::new();
    let mut iter = inner.chars();
    while let Some(ch) = iter.next() {
        if ch != '\\' { result.push(ch); continue; }
        result.push(match iter.next()? {
            'n' => '\n', 'r' => '\r', 't' => '\t', '0' => '\0',
            '\\' => '\\', '"' => '"', '\'' => '\'',
            _ => return None,
        });
    }
    Some(result)
}

fn permission_name(state: PermissionState) -> &'static str {
    match state {
        PermissionState::NotRequired => "not_required",
        PermissionState::NotRequested => "not_requested",
        PermissionState::Granted => "granted",
        PermissionState::Denied => "denied",
        PermissionState::Restricted => "restricted",
        PermissionState::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;
    use crate::parser::parse;

    fn run(source: &str) -> Result<Value, RuntimeError> {
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::new();
        vm.output = false;
        vm.execute(&program)
    }

    fn run_with_root(source: &str, root: &Path) -> Result<Value, RuntimeError> {
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::with_fs_root(root).unwrap();
        vm.output = false;
        vm.execute(&program)
    }


    #[cfg(target_os = "linux")]
    #[test]
    fn mixed_source_extern_c_declaration_registers_and_calls_real_library_symbol() {
        let source = "extern \"C\" function native_cos(value: CDouble) -> CDouble from \"libm.so.6\"\\n native_cos(0.0)\\n";
        let tokens = tokenize(source).expect("mixed source should tokenize");
        let parsed = crate::parser::parse_with_extern_c(&tokens).expect("mixed source should parse");
        assert_eq!(parsed.declarations.len(), 1);
        let mut vm = Interpreter::new();
        unsafe { vm.register_extern_c_declarations(&parsed.declarations) }
            .expect("validated declaration should register");
        assert_eq!(vm.execute(&parsed.program).unwrap(), Value::Float(1.0));
    }

    #[test]
    fn named_reference_lifetimes_execute_through_return_forwarding() {
        let source = "function forward(value: &'a String) -> &'a String:\n    return value\nfunction consume(value: &'a String):\n    print(value)\nlet message = \"alive\"\nconsume(forward(&message))\n";
        assert_eq!(run(source).unwrap(), Value::Nil);
    }

    #[test]
    fn reference_return_preserves_caller_cell_identity() {
        let source = "function forward(value: &String) -> &String:\n    return value\nfunction consume(value: &String):\n    print(value)\nlet message = \"alive\"\nconsume(forward(&message))\n";
        assert_eq!(run(source).unwrap(), Value::Nil);
    }

    #[test]
    fn mutable_reference_return_can_be_forwarded_and_mutates_original_owner() {
        let source = "function forward(value: &mut String) -> &mut String:\n    return value\nfunction update(value: &mut String):\n    value = \"changed\"\nmut message = \"before\"\nupdate(forward(&mut message))\nmessage\n";
        assert_eq!(run(source).unwrap(), Value::String("changed".into()));
    }

    #[test]
    fn returned_reference_does_not_keep_a_local_owner_alive() {
        let source = "function escape(value: &String) -> &String:\n    let local = \"temporary\"\n    return &local\nlet message = \"alive\"\nlet result = escape(&message)\n";
        let result = run(source);
        // Without the static checker, the runtime's weak reference must still
        // become unusable once the function's local binding has been dropped.
        assert!(result.is_err() || matches!(result, Ok(Value::Reference(reference, _)) if reference.upgrade().is_none()));
    }

    #[test]
    fn std_strings_module_uses_the_core_string_implementations() {
        assert_eq!(run("std.strings.upper(\"mosh\")\n").unwrap(), Value::String("MOSH".into()));
        assert_eq!(run("std.strings.split(\"a,b,c\", \",\")\n").unwrap(), Value::List(Rc::new(RefCell::new(vec![
            Value::String("a".into()), Value::String("b".into()), Value::String("c".into())
        ]))));
        assert_eq!(run("std.strings.contains(\"mosh language\", \"language\")\n").unwrap(), Value::Boolean(true));
    }

    #[test]
    fn std_collections_module_exposes_mutating_and_read_only_helpers() {
        assert_eq!(run("let items = [3, 1, 2]\nstd.collections.push(items, 4)\nstd.collections.len(items)\n").unwrap(), Value::Integer(4));
        assert_eq!(run("std.collections.sorted([3, 1, 2])\n").unwrap(), Value::List(Rc::new(RefCell::new(vec![Value::Integer(1), Value::Integer(2), Value::Integer(3)]))));
    }

    #[test]
    fn std_math_module_uses_checked_numeric_helpers() {
        assert_eq!(run("std.math.pow(2, 8)\n").unwrap(), Value::Integer(256));
        assert_eq!(run("std.math.sqrt(81)\n").unwrap(), Value::Float(9.0));
        assert!(run("std.math.sqrt(-1)\n").is_err());
    }

    #[test]
    fn std_modules_reject_unknown_functions() {
        assert!(run("std.math.execute(1)\n").is_err());
        assert!(run("std.strings.execute(1)\n").is_err());
    }

    #[test]
    fn dns_resolves_localhost_to_socket_addresses() {
        let result = run("net.dns.resolve(\"localhost\", 80)\n").unwrap();
        assert!(matches!(result, Value::List(addresses) if !addresses.borrow().is_empty()));
    }

    #[test]
    fn tcp_request_sends_and_receives_over_a_real_loopback_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).unwrap();
            assert_eq!(request, b"ping");
            stream.write_all(b"pong").unwrap();
        });
        let source = format!("net.tcp.request(\"{address}\", \"ping\", 2000)\n");
        assert_eq!(run(&source).unwrap(), Value::String("pong".into()));
        server.join().unwrap();
    }

    #[test]
    fn http_get_sends_validated_custom_headers() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.contains("X-Test: mosh\r\n"));
            assert!(request.contains("Accept-Language: en\r\n"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });
        let source = format!("web.http.get(\"http://{address}/headers\", {{\"X-Test\": \"mosh\", \"Accept-Language\": \"en\"}})\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        assert_eq!(response.borrow().get("status"), Some(&Value::Integer(200)));
        server.join().unwrap();
    }

    #[test]
    fn http_custom_headers_reject_runtime_managed_fields() {
        let error = run("web.http.get(\"http://127.0.0.1/\", 1000, {\"Content-Length\": \"0\"})\n").unwrap_err();
        assert!(error.message.contains("managed by the Mosh runtime"));
    }

    #[test]
    fn http_custom_headers_reject_case_insensitive_duplicates() {
        let error = run("web.http.get(\"http://127.0.0.1/\", {\"X-Test\": \"one\", \"x-test\": \"two\"})\n").unwrap_err();
        assert!(error.message.contains("duplicate HTTP request header"));
    }

    #[test]
    fn http_custom_headers_reject_ignored_trailing_arguments() {
        let get_error = run("web.http.get(\"http://127.0.0.1/\", {\"X-Test\": \"mosh\"}, 123)\n").unwrap_err();
        assert!(get_error.message.contains("unexpected argument after HTTP headers dictionary"));
        let post_error = run("web.http.post(\"http://127.0.0.1/\", \"body\", {\"X-Test\": \"mosh\"}, 123)\n").unwrap_err();
        assert!(post_error.message.contains("unexpected argument after HTTP headers dictionary"));
    }

    #[test]
    fn http_get_parses_status_headers_and_body_from_loopback_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /health?ready=1 HTTP/1.1\r\n"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nhello").unwrap();
        });
        let source = format!("web.http.get(\"http://{address}/health?ready=1\", 2000)\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        let response = response.borrow();
        assert_eq!(response.get("status"), Some(&Value::Integer(200)));
        assert_eq!(response.get("body"), Some(&Value::String("hello".into())));
        let Some(Value::Dict(headers)) = response.get("headers") else { panic!("expected response headers"); };
        assert_eq!(headers.borrow().get("content-type"), Some(&Value::String("text/plain".into())));
        server.join().unwrap();
    }

    #[test]
    fn http_post_sends_utf8_body_and_parses_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("POST /submit HTTP/1.1\r\n"));
            assert!(request.contains("Content-Length: 5\r\n"));
            assert!(request.ends_with("\r\nhello"));
            stream.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 8\r\nConnection: close\r\n\r\naccepted").unwrap();
        });
        let source = format!("web.http.post(\"http://{address}/submit\", \"hello\", 2000)\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        let response = response.borrow();
        assert_eq!(response.get("status"), Some(&Value::Integer(201)));
        assert_eq!(response.get("body"), Some(&Value::String("accepted".into())));
        server.join().unwrap();
    }

    #[test]
    fn http_get_follows_a_root_relative_redirect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (expected_path, response) in [
                (
                    "GET /start HTTP/1.1\r\n",
                    &b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
                ),
                (
                    "GET /final HTTP/1.1\r\n",
                    &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"[..],
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = Vec::new();
                stream.read_to_end(&mut request).unwrap();
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(expected_path), "unexpected request: {request:?}");
                stream.write_all(response).unwrap();
            }
        });
        let source = format!("web.http.get(\"http://{address}/start\", 2000)\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        assert_eq!(response.borrow().get("status"), Some(&Value::Integer(200)));
        assert_eq!(response.borrow().get("body"), Some(&Value::String("ok".into())));
        server.join().unwrap();
    }

    #[test]
    fn http_post_303_redirect_switches_to_get_and_drops_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            first.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("POST /submit HTTP/1.1\r\n"));
            assert!(request.ends_with("\r\nhello"));
            first.write_all(b"HTTP/1.1 303 See Other\r\nLocation: /result\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            drop(first);

            let (mut second, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            second.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /result HTTP/1.1\r\n"), "unexpected redirected request: {request:?}");
            assert!(!request.contains("Content-Length:"));
            assert!(!request.ends_with("\r\nhello"));
            second.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            drop(second);
        });
        let source = format!("web.http.post(\"http://{address}/submit\", \"hello\", 2000)\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        assert_eq!(response.borrow().get("status"), Some(&Value::Integer(200)));
        assert_eq!(response.borrow().get("body"), Some(&Value::String("ok".into())));
        server.join().unwrap();
    }

    #[test]
    fn http_post_307_redirect_preserves_method_and_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            first.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("POST /submit HTTP/1.1\r\n"));
            assert!(request.ends_with("\r\nhello"));
            first.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /retry\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            drop(first);

            let (mut second, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            second.read_to_end(&mut request).unwrap();
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("POST /retry HTTP/1.1\r\n"), "unexpected redirected request: {request:?}");
            assert!(request.contains("Content-Length: 5\r\n"));
            assert!(request.ends_with("\r\nhello"));
            second.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            drop(second);
        });
        let source = format!("web.http.post(\"http://{address}/submit\", \"hello\", 2000)\n");
        let Value::Dict(response) = run(&source).unwrap() else { panic!("expected HTTP response dictionary"); };
        assert_eq!(response.borrow().get("status"), Some(&Value::Integer(200)));
        assert_eq!(response.borrow().get("body"), Some(&Value::String("ok".into())));
        server.join().unwrap();
    }

    #[test]
    fn http_get_decodes_chunked_response_bodies() {
        let response = parse_http_response("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n").unwrap();
        let Value::Dict(response) = response else { panic!("expected HTTP response dictionary"); };
        assert_eq!(response.borrow().get("body"), Some(&Value::String("hello".into())));
    }

    #[test]
    fn http_chunked_decoder_rejects_invalid_size_and_truncated_frames() {
        assert!(decode_chunked_body(b"z\r\nhello\r\n0\r\n\r\n").unwrap_err().contains("malformed chunk size"));
        assert!(decode_chunked_body(b"5\r\nhelloX").unwrap_err().contains("truncated chunked HTTP body"));
    }

    #[test]
    fn http_chunked_decoder_validates_final_trailers() {
        assert!(decode_chunked_body(b"0\r\nTrailer: ok\r\n\r\n").is_ok());
        assert!(decode_chunked_body(b"0\r\nTrailer: missing-terminator\r\n").unwrap_err().contains("unterminated trailer section"));
    }

    #[test]
    fn http_redirect_resolver_handles_absolute_root_relative_and_path_relative_locations() {
        assert_eq!(
            resolve_http_redirect("https://example.com/a/b/page?old=1", "../next").unwrap(),
            "https://example.com/a/next"
        );
        assert_eq!(
            resolve_http_redirect("https://example.com/a/b/page?old=1", "/rooted?q=2").unwrap(),
            "https://example.com/rooted?q=2"
        );
        assert_eq!(
            resolve_http_redirect("http://example.com/a/b/page", "?new=1").unwrap(),
            "http://example.com/a/b/page?new=1"
        );
        assert_eq!(
            resolve_http_redirect("http://example.com/a/page", "https://other.example/final").unwrap(),
            "https://other.example/final"
        );
        assert_eq!(
            resolve_http_redirect("https://example.com/a/page", "//other.example/final").unwrap(),
            "https://other.example/final"
        );
        assert!(resolve_http_redirect("https://example.com/a", "bad path").is_err());
    }

    #[test]
    fn http_url_parser_rejects_ambiguous_or_invalid_authorities_and_targets() {
        assert!(parse_http_url("http://user@example.com/").is_err());
        assert!(parse_http_url("http://bad host/path").is_err());
        assert!(parse_http_url("http://example.com:0/").is_err());
        assert!(parse_http_url("http://2001:db8::1/").is_err());
        assert!(parse_http_url("http://example.com/a b").is_err());
        assert!(parse_http_url("http://[2001:db8::1]/").is_ok());
        assert_eq!(parse_http_url("https://example.com/").unwrap().1, 443);
        assert!(parse_http_url("https://example.com/").unwrap().4);
    }

    #[test]
    fn http_response_parser_rejects_ambiguous_framing_and_duplicate_headers() {
        assert!(parse_http_response("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\nx").unwrap_err().contains("both Transfer-Encoding and Content-Length"));
        assert!(parse_http_response("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx").unwrap_err().contains("duplicate HTTP response headers"));
        assert!(parse_http_response("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n").unwrap_err().contains("only chunked is supported"));
        assert!(parse_http_response("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nxy").unwrap_err().contains("beyond Content-Length"));
    }

    #[test]
    fn https_url_uses_the_tls_transport_scheme() {
        let parsed = parse_http_url("https://example.com/path").unwrap();
        assert_eq!(parsed.1, 443);
        assert_eq!(parsed.4, true);
    }

    #[derive(Debug)]
    struct TestAiBackend;

    impl AiBackend for TestAiBackend {
        fn provider_name(&self) -> &str { "local-test" }
        fn is_available(&self) -> bool { true }
        fn models(&self) -> Vec<String> { vec!["tiny-model".into()] }
        fn supports_embeddings(&self) -> bool { true }
        fn generate_text(&self, request: &AiGenerationRequest) -> Result<crate::ai::AiGenerationResponse, AiError> {
            Ok(crate::ai::AiGenerationResponse {
                text: format!("answer: {}", request.prompt),
                provider: "local-test".into(),
                model: request.model.clone().unwrap_or_else(|| "tiny-model".into()),
                input_tokens: Some(2),
                output_tokens: Some(3),
                finish_reason: Some("stop".into()),
            })
        }
        fn create_embedding(&self, _text: &str, _model: Option<&str>) -> Result<Vec<f32>, AiError> {
            Ok(vec![0.1, 0.2, 0.3])
        }
    }

    #[test]
    fn ai_text_generation_returns_normalized_provider_metadata() {
        let mut interpreter = Interpreter::with_ai_backend(Arc::new(TestAiBackend));
        let source = "ai.text.generate(\"explain borrowing\", {\"model\": \"tiny-model\", \"max_tokens\": 64, \"temperature\": 0.2})\n";
        let result = interpreter.execute(&parse(&tokenize(source).unwrap()).unwrap()).unwrap();
        let Value::Dict(response) = result else { panic!("expected AI response dictionary"); };
        let response = response.borrow();
        assert_eq!(response.get("text"), Some(&Value::String("answer: explain borrowing".into())));
        assert_eq!(response.get("provider"), Some(&Value::String("local-test".into())));
        assert_eq!(response.get("model"), Some(&Value::String("tiny-model".into())));
        assert_eq!(response.get("output_tokens"), Some(&Value::Integer(3)));
    }

    #[test]
    fn ai_embeddings_return_numeric_vectors_and_provider_status() {
        let mut interpreter = Interpreter::with_ai_backend(Arc::new(TestAiBackend));
        let source = "ai.embeddings.create(\"mosh\")\n";
        let result = interpreter.execute(&parse(&tokenize(source).unwrap()).unwrap()).unwrap();
        let Value::List(values) = result else { panic!("expected embedding vector"); };
        let values = values.borrow();
        assert_eq!(values.len(), 3);
        for (actual, expected) in values.iter().zip([0.1_f64, 0.2, 0.3]) {
            let Value::Float(actual) = actual else { panic!("expected numeric embedding value"); };
            assert!((actual - expected).abs() < 1e-6);
        }
        assert_eq!(run("ai.text.is_available()\n").unwrap(), Value::Boolean(false));
    }

    #[test]
    fn ai_runtime_rejects_missing_provider_and_unknown_options() {
        assert_eq!(run("ai.text.generate(\"hello\")\n").unwrap_err().code, "AI_UNAVAILABLE");
        let mut interpreter = Interpreter::with_ai_backend(Arc::new(TestAiBackend));
        let source = "ai.text.generate(\"hello\", {\"unknown\": 1})\n";
        assert_eq!(interpreter.execute(&parse(&tokenize(source).unwrap()).unwrap()).unwrap_err().code, "AI_INVALID_REQUEST");
    }

    #[test]
    fn assert_builtin_accepts_true_and_reports_false_with_message() {
        assert_eq!(run("assert(1 == 1)\n").unwrap(), Value::Nil);
        assert!(run("assert(false)\n").unwrap_err().message.contains("assertion failed"));
        assert!(run("assert(false, \"expected the flag\")\n").unwrap_err().message.contains("expected the flag"));
        assert!(run("assert(true, 42)\n").unwrap_err().message.contains("message must be a string"));
    }

    #[test]
    fn std_stats_computes_descriptive_statistics_for_lists_and_tuples() {
        let mean = run("std.stats.mean([1, 2, 3, 4, 5])\n").unwrap();
        assert_eq!(mean, Value::Float(3.0));
        let median = run("std.stats.median((1, 9, 3, 7))\n").unwrap();
        assert_eq!(median, Value::Float(5.0));
        let variance = run("std.stats.variance([1, 2, 3])\n").unwrap();
        let Value::Float(variance) = variance else { panic!("expected variance"); };
        assert!((variance - 2.0 / 3.0).abs() < 1e-10);
        let deviation = run("std.stats.standard_deviation([1, 2, 3])\n").unwrap();
        let Value::Float(deviation) = deviation else { panic!("expected standard deviation"); };
        assert!((deviation - (2.0_f64 / 3.0).sqrt()).abs() < 1e-10);
    }

    #[test]
    fn std_stats_rejects_empty_non_numeric_and_non_finite_inputs() {
        assert!(run("std.stats.mean([])\n").unwrap_err().message.contains("must not be empty"));
        assert!(run("std.stats.mean([1, \"two\"])\n").unwrap_err().message.contains("only numbers"));
        assert!(run("std.stats.mean(42)\n").unwrap_err().message.contains("list or tuple"));
    }

    #[test]
    fn std_json_round_trips_nested_values_and_rejects_invalid_input() {
        assert_eq!(run("let x = std.json.decode(\"{\\\"name\\\":\\\"Mosh\\\",\\\"items\\\":[1,true,null]}\")\nx[\"items\"][1]\n").unwrap(), Value::Boolean(true));
        assert_eq!(run("std.json.encode({\"z\": 2, \"a\": [true, \"ok\"]})\n").unwrap(), Value::String("{\"a\":[true,\"ok\"],\"z\":2}".into()));
        assert_eq!(run("std.json.decode(\"{bad}\")\n").unwrap_err().code, "JSON_ERROR");
    }
    #[test]
    fn std_time_exposes_utc_and_epoch_clock() {
        assert!(matches!(run("std.time.now()\n").unwrap(), Value::String(v) if v.ends_with('Z')));
        assert!(matches!(run("std.time.unix_seconds()\n").unwrap(), Value::Integer(v) if v>0));
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(run("std.time.sleep_ms(0)\n").unwrap(), Value::Nil);
    }
    #[test]
    fn runtime_error_has_stable_machine_readable_code() {
        assert_eq!(run("1 / 0\n").unwrap_err().code, "MATH_DIVISION_BY_ZERO");
        assert_eq!(run("raise \"division by zero\"\n").unwrap_err().code, "RUNTIME_ERROR");
        assert_eq!(run("raise \"integer overflow\"\n").unwrap_err().code, "RUNTIME_ERROR");
    }

    #[test]
    fn integer_overflow_uses_its_explicit_error_category() {
        assert_eq!(
            run("9223372036854775807 + 1\n").unwrap_err().code,
            "MATH_OVERFLOW"
        );
    }

    #[test]
    fn std_files_reads_writes_appends_and_lists_real_files() {
        let root = std::env::temp_dir().join(format!("mosh-std-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let run_sandboxed = |source: &str| {
            let tokens = crate::lexer::tokenize(source).unwrap();
            let program = crate::parser::parse(&tokens).unwrap();
            Interpreter::with_fs_root(&root).unwrap().execute(&program)
        };
        assert_eq!(run_sandboxed("std.files.create_dir(\"nested\")\n").unwrap(), Value::Nil);
        assert_eq!(run_sandboxed("std.files.write_text(\"nested/sample.txt\", \"hello\")\n").unwrap(), Value::Nil);
        run_sandboxed("std.files.append_text(\"nested/sample.txt\", \" world\")\n").unwrap();
        assert_eq!(run_sandboxed("std.files.read_text(\"nested/sample.txt\")\n").unwrap(), Value::String("hello world".into()));
        assert_eq!(run_sandboxed("std.files.file_size(\"nested/sample.txt\")\n").unwrap(), Value::Integer(11));
        assert_eq!(run_sandboxed("std.files.exists(\"nested/sample.txt\")\n").unwrap(), Value::Boolean(true));
        assert_eq!(run_sandboxed("std.files.list_dir(\"nested\")\n").unwrap(), Value::List(Rc::new(RefCell::new(vec![Value::String("sample.txt".into())]))));
        assert!(run_sandboxed("std.files.read_text(1)\n").is_err());
        assert!(run_sandboxed("std.files.write_text(\"x\", 1)\n").is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn std_paths_exposes_platform_path_operations() {
        assert_eq!(run("std.paths.join(\"folder\", \"file.mosh\")\n").unwrap(), Value::String(Path::new("folder").join("file.mosh").to_string_lossy().into_owned()));
        assert_eq!(run("std.paths.file_name(\"folder/file.mosh\")\n").unwrap(), Value::String("file.mosh".into()));
        assert_eq!(run("std.paths.extension(\"folder/file.mosh\")\n").unwrap(), Value::String("mosh".into()));
        assert_eq!(run("std.paths.stem(\"folder/file.mosh\")\n").unwrap(), Value::String("file".into()));
        assert_eq!(run("std.paths.parent(\"folder/file.mosh\")\n").unwrap(), Value::String("folder".into()));
        assert_eq!(run("std.paths.is_absolute(\"relative/file\")\n").unwrap(), Value::Boolean(false));
        assert!(run("std.paths.is_file(\"Cargo.toml\")\n").is_ok());
        assert!(run("std.paths.join(\"a\", \"b\", \"c\")\n").is_err());
        assert!(run("std.paths.file_name(1)\n").is_err());
    }

    #[test]
    fn std_env_reads_environment_and_process_metadata() {
        let key = format!("MOSH_TEST_{}_VALUE", std::process::id());
        std::env::set_var(&key, "runtime-value");
        let source = format!("std.env.get(\"{key}\")\n");
        assert_eq!(run(&source).unwrap(), Value::String("runtime-value".into()));
        let missing = format!("std.env.get(\"{key}_MISSING\", \"fallback\")\n");
        assert_eq!(run(&missing).unwrap(), Value::String("fallback".into()));
        let has = format!("std.env.has(\"{key}\")\n");
        assert_eq!(run(&has).unwrap(), Value::Boolean(true));
        assert!(matches!(run("std.env.args()\n").unwrap(), Value::List(_)));
        assert!(matches!(run("std.env.current_exe()\n").unwrap(), Value::String(path) if !path.is_empty()));
        std::env::remove_var(key);
    }

    #[test]
    fn imports_module_values_and_functions_in_an_isolated_namespace() {
        let root = std::env::temp_dir().join(format!("mosh-module-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let module_path = root.join("math.mosh");
        let main_path = root.join("main.mosh");
        std::fs::write(&module_path, "let answer = 40\nfunction add_two(value: Int) -> Int:\n    return value + 2\n").unwrap();
        let source = "import \"math.mosh\" as math\nmath.add_two(math.answer)\n";
        std::fs::write(&main_path, source).unwrap();
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::with_fs_root(&root).unwrap();
        vm.set_source_path(&main_path);
        assert_eq!(vm.execute(&program).unwrap(), Value::Integer(42));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn imported_names_do_not_leak_into_the_importer() {
        let root = std::env::temp_dir().join(format!("mosh-module-isolation-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("values.mosh"), "let hidden = 9\n").unwrap();
        let source = "import \"values.mosh\" as values\nhidden\n";
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::with_fs_root(&root).unwrap();
        vm.set_source_path(root.join("main.mosh"));
        let error = vm.execute(&program).unwrap_err();
        assert!(error.message.contains("undefined variable 'hidden'"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repeated_imports_reuse_the_initialized_module() {
        let root = std::env::temp_dir().join(format!("mosh-module-cache-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("state.mosh"), "mut count = 0\nfunction increment():\n    count = count + 1\n").unwrap();
        let source = "import \"state.mosh\" as first\nimport \"state.mosh\" as second\nfirst.increment()\nsecond.count\n";
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::with_fs_root(&root).unwrap();
        vm.set_source_path(root.join("main.mosh"));
        assert_eq!(vm.execute(&program).unwrap(), Value::Integer(1));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn detects_direct_and_indirect_circular_imports() {
        let root = std::env::temp_dir().join(format!("mosh-module-cycle-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.mosh"), "import \"b.mosh\" as b\n").unwrap();
        std::fs::write(root.join("b.mosh"), "import \"a.mosh\" as a\n").unwrap();
        let source = "import \"a.mosh\" as a\n";
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        let mut vm = Interpreter::with_fs_root(&root).unwrap();
        vm.set_source_path(root.join("main.mosh"));
        let error = vm.execute(&program).unwrap_err();
        assert!(error.message.contains("circular import detected"));
        assert!(error.message.contains("a.mosh") && error.message.contains("b.mosh"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn supports_numeric_math_and_conversions() {
        assert_eq!(run("abs(-9)\n").unwrap(), Value::Integer(9));
        assert_eq!(run("sqrt(81)\n").unwrap(), Value::Float(9.0));
        assert_eq!(run("floor(4.8)\n").unwrap(), Value::Float(4.0));
        assert_eq!(run("ceil(4.2)\n").unwrap(), Value::Float(5.0));
        assert_eq!(run("round(4.6)\n").unwrap(), Value::Float(5.0));
        assert_eq!(run("pow(2, 10)\n").unwrap(), Value::Integer(1024));
        assert_eq!(run("pow(2, -2)\n").unwrap(), Value::Float(0.25));
        assert_eq!(run("int(\"42\")\n").unwrap(), Value::Integer(42));
        assert_eq!(run("float(\"2.5\")\n").unwrap(), Value::Float(2.5));
        assert_eq!(run("str(42)\n").unwrap(), Value::String("42".into()));
        assert_eq!(run("type([1])\n").unwrap(), Value::String("list".into()));
    }

    #[test]
    fn range_handles_i64_boundary_steps_without_false_overflow() {
        assert_eq!(
            run("range(9223372036854775806, 9223372036854775807, 2)\n").unwrap(),
            Value::List(Rc::new(RefCell::new(vec![Value::Integer(i64::MAX - 1)])))
        );
        assert_eq!(
            run("range(-9223372036854775807, -9223372036854775807 - 1, -2)\n").unwrap(),
            Value::List(Rc::new(RefCell::new(vec![Value::Integer(i64::MIN + 1)])))
        );
        assert_eq!(
            run("range(5, -1, -2)\n").unwrap(),
            Value::List(Rc::new(RefCell::new(vec![
                Value::Integer(5), Value::Integer(3), Value::Integer(1)
            ])))
        );
    }

    #[test]
    fn supports_min_max_sum_and_range() {
        assert_eq!(run("min(8, 2, 5)\n").unwrap(), Value::Integer(2));
        assert_eq!(run("max(8, 2, 5.5)\n").unwrap(), Value::Float(8.0));
        assert_eq!(run("sum([1, 2, 3, 4])\n").unwrap(), Value::Integer(10));
        assert_eq!(run("sum((1, 2.5, 3))\n").unwrap(), Value::Float(6.5));
        assert_eq!(run("mut total = 0\nfor n in range(1, 6):\n    total = total + n\ntotal\n").unwrap(), Value::Integer(15));
        assert_eq!(run("range(5, 0, -2)[2]\n").unwrap(), Value::Integer(1));
    }

    #[test]
    fn numeric_builtins_reject_invalid_inputs_and_overflow() {
        assert!(run("sqrt(-1)\n").unwrap_err().message.contains("negative"));
        assert!(run("abs(-9223372036854775807 - 1)\n").unwrap_err().message.contains("overflow"));
        assert!(run("pow(2, 100)\n").unwrap_err().message.contains("overflow"));
        assert!(run("int(\"hello\")\n").unwrap_err().message.contains("cannot convert"));
        assert!(run("range(1, 5, 0)\n").unwrap_err().message.contains("cannot be zero"));
        assert!(run("sum([1, \"bad\"])\n").unwrap_err().message.contains("must all be numbers"));
    }

    #[test]
    fn evaluates_arithmetic_and_variables() {
        assert_eq!(run("let answer = 6 * 7\nanswer\n").unwrap(), Value::Integer(42));
    }

    #[test]
    fn mut_variables_can_be_reassigned() {
        assert_eq!(run("mut count = 1\ncount = count + 1\ncount\n").unwrap(), Value::Integer(2));
    }

    #[test]
    fn immutable_variables_reject_assignment() {
        let error = run("let count = 1\ncount = 2\n").unwrap_err();
        assert!(error.message.contains("immutable"));
    }

    #[test]
    fn runs_if_else_and_while_loops() {
        assert_eq!(run("mut n = 0\nwhile n < 4:\n    n = n + 1\nmut result = 0\nif n == 4:\n    result = n\nelse:\n    result = 0\nresult\n").unwrap(), Value::Integer(4));
    }

    #[test]
    fn runs_functions_and_returns() {
        assert_eq!(run("function add(a: Int, b: Int) -> Int:\n    return a + b\nadd(20, 22)\n").unwrap(), Value::Integer(42));
    }

    #[test]
    fn detects_division_by_zero() {
        assert!(run("1 / 0\n").unwrap_err().message.contains("division by zero"));
    }

    #[test]
    fn decodes_string_escapes_and_concatenates() {
        assert_eq!(run("let name = \"Mo\\nsh\"\nname + \"!\"\n").unwrap(), Value::String("Mo\nsh!".into()));
    }

    #[test]
    fn creates_lists_and_reads_positive_and_negative_indexes() {
        assert_eq!(run("let values = [10, 20, 30]\nvalues[0]\n").unwrap(), Value::Integer(10));
        assert_eq!(run("let values = [10, 20, 30]\nvalues[-1]\n").unwrap(), Value::Integer(30));
    }

    #[test]
    fn mutates_list_items_and_supports_push_pop_and_len() {
        assert_eq!(run("mut values = [1, 2]\nvalues[0] = 9\npush(values, 3)\nlet removed = pop(values)\nlen(values) + values[0] + removed\n").unwrap(), Value::Integer(14));
        assert!(run("len(1)\n").unwrap_err().message.contains("tuple, or string"));
    }

    #[test]
    fn iterates_over_lists_and_strings() {
        assert_eq!(run("mut total = 0\nfor value in [1, 2, 3, 4]:\n    total = total + value\ntotal\n").unwrap(), Value::Integer(10));
        assert_eq!(run("mut count = 0\nfor character in \"mosh\":\n    count = count + 1\ncount\n").unwrap(), Value::Integer(4));
    }

    #[test]
    fn reports_invalid_list_indexes_and_empty_pop() {
        assert!(run("let values = [1]\nvalues[2]\n").unwrap_err().message.contains("out of range"));
        assert!(run("let values = []\npop(values)\n").unwrap_err().message.contains("empty list"));
    }

    #[test]
    fn creates_indexes_mutates_and_iterates_dictionaries() {
        assert_eq!(run("let user = {\"name\": \"Mosh\", \"score\": 7}\nuser[\"name\"]\n").unwrap(), Value::String("Mosh".into()));
        assert_eq!(run("mut user = {\"score\": 1}\nuser[\"score\"] = 9\nuser[\"score\"]\n").unwrap(), Value::Integer(9));
        assert_eq!(run("mut user = {\"b\": 2, \"a\": 1}\nlet names = keys(user)\nmut total = 0\nfor name in names:\n    total = total + user[name]\ntotal + len(user)\n").unwrap(), Value::Integer(5));
        assert_eq!(run("mut user = {\"name\": \"Mosh\"}\nlet found = has_key(user, \"name\")\nlet removed = remove(user, \"name\")\nlen(user)\n").unwrap(), Value::Integer(0));
    }

    #[test]
    fn reports_missing_dictionary_keys_and_invalid_key_types() {
        assert!(run("let data = {\"x\": 1}\ndata[\"missing\"]\n").unwrap_err().message.contains("no key"));
        assert!(run("let data = {\"x\": 1}\ndata[0]\n").unwrap_err().message.contains("key must be a string"));
    }

    #[test]
    fn supports_tuple_values_indexing_iteration_and_length() {
        assert_eq!(run("let pair = (10, \"Mosh\")\npair[1]\n").unwrap(), Value::String("Mosh".into()));
        assert_eq!(run("let pair = (10, 20, 30)\npair[-1]\n").unwrap(), Value::Integer(30));
        assert_eq!(run("let pair = (2, 3, 4)\nmut total = 0\nfor value in pair:\n    total = total + value\ntotal + len(pair)\n").unwrap(), Value::Integer(12));
        assert_eq!(run("let empty = ()\nlen(empty)\n").unwrap(), Value::Integer(0));
    }

    #[test]
    fn supports_string_transformations_search_replace_split_and_join() {
        assert_eq!(run("upper(\"mosh\")\n").unwrap(), Value::String("MOSH".into()));
        assert_eq!(run("lower(\"MOSH\")\n").unwrap(), Value::String("mosh".into()));
        assert_eq!(run("trim(\"  hello  \")\n").unwrap(), Value::String("hello".into()));
        assert_eq!(run("replace(\"one fish\", \"fish\", \"bird\")\n").unwrap(), Value::String("one bird".into()));
        assert_eq!(run("let words = split(\"red,green,blue\", \",\" )\njoin(words, \"-\")\n").unwrap(), Value::String("red-green-blue".into()));
        assert_eq!(run("contains(\"Mosh language\", \"language\")\n").unwrap(), Value::Boolean(true));
        assert_eq!(run("starts_with(\"Mosh\", \"Mo\")\n").unwrap(), Value::Boolean(true));
        assert_eq!(run("ends_with(\"Mosh\", \"sh\")\n").unwrap(), Value::Boolean(true));
    }

    #[test]
    fn rejects_invalid_string_operation_arguments() {
        assert!(run("split(\"abc\", \"\")\n").unwrap_err().message.contains("cannot be empty"));
        assert!(run("join([\"a\", 2], \",\" )\n").unwrap_err().message.contains("only strings"));
    }

    #[test]
    fn catches_runtime_errors_and_exposes_error_message() {
        let source = r#"mut message = ""
try:
    let value = 10 / 0
catch error:
    message = error
message
"#;
        let result = run(source).unwrap();
        assert!(matches!(result, Value::String(message) if message.contains("division by zero")));
    }

    #[test]
    fn raises_explicit_errors_and_propagates_them_through_functions() {
        let source = "function fail():\n    raise \"deliberate failure\"\nmut message = \"\"\ntry:\n    fail()\ncatch error:\n    message = error\nmessage\n";
        let result = run(source).unwrap();
        assert!(matches!(result, Value::String(message) if message.contains("deliberate failure")));
    }

    #[test]
    fn try_success_skips_catch_and_nested_catch_handles_errors() {
        let source = "mut result = 0\ntry:\n    try:\n        result = 1\n    catch inner:\n        result = 2\ncatch outer:\n    result = 3\nresult\n";
        assert_eq!(run(source).unwrap(), Value::Integer(1));
    }

    #[test]
    fn filesystem_builtins_use_the_real_filesystem() {
        let root = std::env::temp_dir().join(format!("mosh-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = "create_dir(\"nested\")\nwrite_text(\"nested/notes.txt\", \"hello\")\nappend_text(\"nested/notes.txt\", \" mosh\")\nread_text(\"nested/notes.txt\")\n";
        assert_eq!(run_with_root(source, &root).unwrap(), Value::String("hello mosh".into()));
        assert_eq!(run_with_root("file_exists(\"nested/notes.txt\")\n", &root).unwrap(), Value::Boolean(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn filesystem_builtins_report_io_and_argument_errors() {
        let root = std::env::temp_dir().join(format!("mosh-io-errors-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(run_with_root("read_text(\"missing/file.txt\")\n", &root).unwrap_err().message.contains("read_text() failed"));
        assert!(run_with_root("write_text(1, \"x\")\n", &root).unwrap_err().message.contains("must be strings"));
        assert!(run_with_root("file_exists()\n", &root).unwrap_err().message.contains("expects one path"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn path_utilities_inspect_join_and_list_real_paths() {
        let root = std::env::temp_dir().join(format!("mosh-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested").join("b.txt"), "hello").unwrap();
        std::fs::write(root.join("nested").join("a.txt"), "mosh!").unwrap();
        let source = "let dir = \"nested\"\nlet file = path_join(dir, \"a.txt\")\nlet entries = list_dir(dir)\nfile_size(file) + len(entries)\n";
        assert_eq!(run_with_root(source, &root).unwrap(), Value::Integer(7));
        assert_eq!(run_with_root("is_file(\"nested/a.txt\")\n", &root).unwrap(), Value::Boolean(true));
        assert_eq!(run_with_root("is_dir(\"nested\")\n", &root).unwrap(), Value::Boolean(true));
        let listing = run_with_root("list_dir(\"nested\")\n", &root).unwrap();
        assert_eq!(listing, Value::List(Rc::new(RefCell::new(vec![Value::String("a.txt".into()), Value::String("b.txt".into())]))));
        assert!(matches!(run("current_dir()\n").unwrap(), Value::String(_)));
        assert!(matches!(run_with_root("absolute_path(\"nested\")\n", &root).unwrap(), Value::String(_)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn path_utilities_validate_arguments_and_report_file_errors() {
        let root = std::env::temp_dir().join(format!("mosh-path-errors-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(run_with_root("path_join()\n", &root).unwrap_err().message.contains("at least one"));
        assert!(run_with_root("path_join(\"a\", 1)\n", &root).unwrap_err().message.contains("must be strings"));
        assert!(run_with_root("file_size(\"missing-file\")\n", &root).unwrap_err().message.contains("file_size() failed"));
        assert!(run_with_root("list_dir(\"missing-dir\")\n", &root).unwrap_err().message.contains("list_dir() failed"));
        assert!(run_with_root("current_dir(\"extra\")\n", &root).unwrap_err().message.contains("no arguments"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn supports_sorted_reverse_and_dictionary_values() {
        assert_eq!(run("sorted([4, 1, 3, 2])\n").unwrap(),
            Value::List(Rc::new(RefCell::new(vec![Value::Integer(1), Value::Integer(2), Value::Integer(3), Value::Integer(4)]))));
        assert_eq!(run("sorted([\"pear\", \"apple\", \"mango\"])\n").unwrap(),
            Value::List(Rc::new(RefCell::new(vec![Value::String("apple".into()), Value::String("mango".into()), Value::String("pear".into())]))));
        assert_eq!(run("reverse([1, 2, 3])[0]\n").unwrap(), Value::Integer(3));
        assert_eq!(run("reverse(\"mosh\")\n").unwrap(), Value::String("hsom".into()));
        assert_eq!(run("let data = {\"b\": 20, \"a\": 10}\nvalues(data)[0]\n").unwrap(), Value::Integer(10));
        assert!(run("sorted([1, \"two\"])\n").unwrap_err().message.contains("all be numbers or all be strings"));
        assert!(run("values([1, 2])\n").unwrap_err().message.contains("dictionary"));
    }

    #[test]
    fn collection_helpers_do_not_alias_nested_mutable_values() {
        let values_source = "mut data = {\"nested\": [1]}\nmut extracted = values(data)\npush(extracted[0], 2)\nlen(data[\"nested\"])\n";
        assert_eq!(run(values_source).unwrap(), Value::Integer(1));

        let reverse_source = "mut data = [[1], [2]]\nmut extracted = reverse(data)\npush(extracted[0], 9)\nlen(data[1])\n";
        assert_eq!(run(reverse_source).unwrap(), Value::Integer(1));
    }

    #[test]
    fn deep_collection_clone_preserves_cycles_without_aliasing_original_storage() {
        let original = Rc::new(RefCell::new(Vec::new()));
        let value = Value::List(original.clone());
        original.borrow_mut().push(value.clone());

        let cloned = super::deep_clone_value(&value, &mut HashMap::new());
        let Value::List(cloned_storage) = cloned else { panic!("expected cloned list"); };
        let nested = cloned_storage.borrow();
        let Value::List(nested_storage) = &nested[0] else { panic!("expected nested list"); };
        assert!(Rc::ptr_eq(&cloned_storage, nested_storage));
        assert!(!Rc::ptr_eq(&original, &cloned_storage));
    }

    #[test]
    fn loop_iteration_does_not_alias_nested_mutable_collections() {
        let list_source = "mut matrix = [[1]]\nfor row in matrix:\n    push(row, 2)\nlen(matrix[0])\n";
        assert_eq!(run(list_source).unwrap(), Value::Integer(1));

        let tuple_source = "let pair = ([1],)\nfor item in pair:\n    push(item, 2)\nlen(pair[0])\n";
        assert_eq!(run(tuple_source).unwrap(), Value::Integer(1));
    }

    #[test]
    fn camera_vision_statistics_respect_row_and_pixel_strides() {
        let mut interpreter = Interpreter::new();
        interpreter.set_camera_frame(Some(LumaFrame::new(2, 2, 0, 7, 4, 2, vec![10, 0, 20, 0, 30, 0, 40]).unwrap()));
        let evaluate = |interpreter: &mut Interpreter, source: &str| {
            let program = parse(&tokenize(source).unwrap()).unwrap();
            interpreter.execute(&program).unwrap()
        };
        assert_eq!(evaluate(&mut interpreter, "device.camera.mean_luma()\n"), Value::Integer(25));
        assert_eq!(evaluate(&mut interpreter, "device.camera.min_luma()\n"), Value::Integer(10));
        assert_eq!(evaluate(&mut interpreter, "device.camera.max_luma()\n"), Value::Integer(40));
        assert_eq!(evaluate(&mut interpreter, "device.camera.count_above(20)\n"), Value::Integer(2));
        let histogram = evaluate(&mut interpreter, "device.camera.histogram()\n");
        let Value::List(bins) = histogram else { panic!("expected histogram list"); };
        assert_eq!(bins.borrow().len(), 256);
        assert_eq!(bins.borrow()[10], Value::Integer(1));
        assert_eq!(bins.borrow()[40], Value::Integer(1));
    }

    #[test]
    fn camera_threshold_mask_and_regions_are_stride_aware_and_deterministic() {
        let mut interpreter = Interpreter::new();
        interpreter.set_camera_frame(Some(LumaFrame::new(3, 2, 0, 9, 8, 2,
            vec![0, 255, 90, 255, 90, 255, 255, 255, 90, 255, 0, 255, 0]).unwrap()));
        let evaluate = |interpreter: &mut Interpreter, source: &str| {
            let program = parse(&tokenize(source).unwrap()).unwrap();
            interpreter.execute(&program).unwrap()
        };
        let mask = evaluate(&mut interpreter, "device.camera.threshold_mask(50)\n");
        let Value::Dict(mask) = mask else { panic!("expected threshold mask dictionary"); };
        assert_eq!(mask.borrow().get("width"), Some(&Value::Integer(3)));
        assert_eq!(mask.borrow().get("height"), Some(&Value::Integer(2)));
        let mask_entries = mask.borrow();
        let Some(Value::List(bits)) = mask_entries.get("mask") else { panic!("expected mask list"); };
        assert_eq!(*bits.borrow(), vec![Value::Integer(0), Value::Integer(1), Value::Integer(1), Value::Integer(1), Value::Integer(0), Value::Integer(0)]);
        let regions = evaluate(&mut interpreter, "device.camera.regions(50)\n");
        let Value::List(regions) = regions else { panic!("expected region list"); };
        let region_values = regions.borrow();
        assert_eq!(region_values.len(), 2);
        let Value::Dict(first) = &region_values[0] else { panic!("expected region dictionary"); };
        assert_eq!(first.borrow().get("x"), Some(&Value::Integer(1)));
        assert_eq!(first.borrow().get("y"), Some(&Value::Integer(0)));
        assert_eq!(first.borrow().get("width"), Some(&Value::Integer(2)));
        assert_eq!(first.borrow().get("height"), Some(&Value::Integer(1)));
        assert_eq!(first.borrow().get("area"), Some(&Value::Integer(2)));
        let filtered = evaluate(&mut interpreter, "device.camera.regions(50, 2)\n");
        let Value::List(filtered) = filtered else { panic!("expected filtered regions"); };
        assert_eq!(filtered.borrow().len(), 1);
    }

    #[test]
    fn camera_vision_mask_and_regions_validate_arguments_and_pixel_limit() {
        assert!(run("device.camera.threshold_mask(256)\n").unwrap_err().message.contains("0 to 255"));
        assert!(run("device.camera.regions(10, 0)\n").unwrap_err().message.contains("positive integer"));
        assert!(run("device.camera.regions(10)\n").unwrap_err().message.contains("no camera frame"));
        let mut interpreter = Interpreter::new();
        interpreter.set_camera_frame(Some(LumaFrame::new(1001, 1000, 0, 1, 1001, 1, vec![0; 1_001_000]).unwrap()));
        let program = parse(&tokenize("device.camera.threshold_mask(10)\n").unwrap()).unwrap();
        assert!(interpreter.execute(&program).unwrap_err().message.contains("1000000-pixel safety limit"));
    }

    #[test]
    fn camera_vision_statistics_validate_threshold_and_frame_presence() {
        assert!(run("device.camera.count_above(256)\n").unwrap_err().message.contains("0 to 255"));
        assert!(run("device.camera.mean_luma()\n").unwrap_err().message.contains("no camera frame"));
    }

    #[test]
    fn exposes_device_namespace_without_claiming_unregistered_hardware() {
        assert_eq!(run("device.camera.is_supported()\n").unwrap(), Value::Boolean(false));
        assert_eq!(run("device.wifi_direct.is_available()\n").unwrap(), Value::Boolean(false));
        assert_eq!(run("device.sensors.is_supported()\n").unwrap(), Value::Boolean(false));
        assert_eq!(run("device.wifi.is_supported()\n").unwrap(), Value::Boolean(false));
        assert_eq!(run("device.nfc.is_supported()\n").unwrap(), Value::Boolean(false));
        assert_eq!(run("device.camera.permission()\n").unwrap(), Value::String("unknown".into()));
        let status = run("device.camera.capabilities()\n").unwrap();
        let Value::Dict(status) = status else { panic!("expected capability dictionary"); };
        assert_eq!(status.borrow().get("supported"), Some(&Value::Boolean(false)));
        assert_eq!(status.borrow().get("available"), Some(&Value::Boolean(false)));
        assert!(matches!(status.borrow().get("limitations"), Some(Value::List(_))));
    }

    #[derive(Debug)]
    struct SensorInventoryBackend;

    impl crate::device::DeviceBackend for SensorInventoryBackend {
        fn platform(&self) -> crate::device::Platform { crate::device::Platform::Android }
        fn capability(&self, module: &str) -> crate::device::Capability {
            if module == "device.sensors" {
                crate::device::Capability {
                    module: module.into(), platform: crate::device::Platform::Android, supported: true, available: true,
                    permission: crate::device::PermissionState::NotRequired,
                    features: vec!["sensor_inventory".into()], limitations: Vec::new(),
                }
            } else {
                crate::device::Capability::unsupported(module, crate::device::Platform::Android, "not provided")
            }
        }
        fn permission_state(&self, _module: &str) -> Result<crate::device::PermissionState, crate::device::DeviceError> {
            Ok(crate::device::PermissionState::NotRequired)
        }
        fn request_permission(&self, _module: &str) -> Result<crate::device::PermissionState, crate::device::DeviceError> {
            Ok(crate::device::PermissionState::NotRequired)
        }
        fn read_sensors(&self) -> Result<Vec<crate::device::SensorInfo>, crate::device::DeviceError> {
            Ok(vec![crate::device::SensorInfo {
                sensor_type: 1, name: "Accelerometer".into(), vendor: "Example".into(), version: 1,
                max_range: 39.2, resolution: 0.01, power_ma: 0.2, wake_up: false,
            }])
        }
    }

    #[test]
    fn device_sensors_list_returns_host_inventory_as_mosh_values() {
        let mut interpreter = Interpreter::with_device_backend(Arc::new(SensorInventoryBackend));
        let program = parse(&tokenize("device.sensors.list()\n").unwrap()).unwrap();
        let result = interpreter.execute(&program).unwrap();
        let Value::List(sensors) = result else { panic!("expected sensor list"); };
        assert_eq!(sensors.borrow().len(), 1);
        let Value::Dict(sensor) = &sensors.borrow()[0] else { panic!("expected sensor dictionary"); };
        assert_eq!(sensor.borrow().get("name"), Some(&Value::String("Accelerometer".into())));
        assert_eq!(sensor.borrow().get("type"), Some(&Value::Integer(1)));
    }
    #[test]
    fn device_namespace_rejects_unknown_methods_and_arguments() {
        assert!(run("device.camera.unknown_method()\n").unwrap_err().message.contains("no method"));
        assert!(run("device.camera.is_supported(1)\n").unwrap_err().message.contains("expects no arguments"));
    }

    #[test]
    fn device_permission_request_is_an_explicit_unsupported_error_without_adapter() {
        let source = r#"mut message = ""
try:
    device.camera.request_permission()
catch error:
    message = error
message
"#;
        let result = run(source).unwrap();
        assert!(matches!(result, Value::String(message) if message.contains("Unsupported")));
    }

    #[test]
    fn battery_read_uses_injected_sysfs_backend() {
        let root = std::env::temp_dir().join(format!("mosh-interpreter-battery-{}", std::process::id()));
        let battery = root.join("BAT0");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&battery).unwrap();
        fs::write(battery.join("type"), "Battery\n").unwrap();
        fs::write(battery.join("present"), "1\n").unwrap();
        fs::write(battery.join("capacity"), "64\n").unwrap();
        fs::write(battery.join("status"), "Charging\n").unwrap();

        let backend = std::sync::Arc::new(crate::device::SysfsBackend::with_root(&root, crate::device::Platform::Linux));
        let mut interpreter = Interpreter::with_device_backend(backend);
        let source = "device.battery.read()\n";
        let program = parse(&tokenize(source).unwrap()).unwrap();
        let result = interpreter.execute(&program).unwrap();
        let Value::Dict(values) = result else { panic!("expected battery reading dictionary"); };
        assert_eq!(values.borrow().get("capacity_percent"), Some(&Value::Float(64.0)));
        assert_eq!(values.borrow().get("state"), Some(&Value::String("Charging".into())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn memory_ram_alias_and_cpu_reads_use_injected_procfs_backend() {
        let root = std::env::temp_dir().join(format!("mosh-interpreter-proc-{}", std::process::id()));
        let power = root.join("power");
        let proc = root.join("proc");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&power).unwrap();
        fs::create_dir_all(&proc).unwrap();
        fs::write(proc.join("meminfo"), "MemTotal: 8192000 kB\nMemFree: 1024000 kB\nMemAvailable: 2048000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n").unwrap();
        fs::write(proc.join("cpuinfo"), "processor : 0\nmodel name : Mosh Test CPU\nprocessor : 1\n").unwrap();

        let backend = std::sync::Arc::new(crate::device::SysfsBackend::with_paths(
            &power, &proc, crate::device::Platform::Linux
        ));
        let mut interpreter = Interpreter::with_device_backend(backend);
        let source = r#"let memory = device.memory.read()
let ram = device.ram.read()
let cpu = device.cpu.read()
memory["total_bytes"] + ram["available_bytes"] + cpu["logical_cores"]
"#;
        let program = parse(&tokenize(source).unwrap()).unwrap();
        assert_eq!(interpreter.execute(&program).unwrap(), Value::Integer(10_485_760_002));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn storage_and_fs_alias_list_real_mount_inventory_from_backend() {
        let root = std::env::temp_dir().join(format!("mosh-interpreter-mounts-{}", std::process::id()));
        let power = root.join("power");
        let proc = root.join("proc");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&power).unwrap();
        fs::create_dir_all(&proc).unwrap();
        fs::write(proc.join("mounts"), "/dev/root / ext4 rw,relatime 0 0\n/dev/sda1 /mnt/data ext4 ro,nosuid 0 0\n").unwrap();
        let backend = std::sync::Arc::new(crate::device::SysfsBackend::with_paths(
            &power, &proc, crate::device::Platform::Linux
        ));
        let mut interpreter = Interpreter::with_device_backend(backend);
        let source = r#"let mounts = device.storage.volumes()
let alias_mounts = device.fs.volumes()
len(mounts) + len(alias_mounts)
"#;
        let program = parse(&tokenize(source).unwrap()).unwrap();
        assert_eq!(interpreter.execute(&program).unwrap(), Value::Integer(4));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn module_registry_lists_namespaces_and_reports_implementation_status() {
        let all = run("modules()\n").unwrap();
        let Value::List(all) = all else { panic!("expected namespace list"); };
        assert!(all.borrow().contains(&Value::String("ai".into())));
        assert!(all.borrow().contains(&Value::String("device".into())));

        let implemented = run("implemented_modules()\n").unwrap();
        let Value::List(implemented) = implemented else { panic!("expected implemented namespace list"); };
        assert!(implemented.borrow().contains(&Value::String("std".into())));
        assert!(implemented.borrow().contains(&Value::String("device".into())));
        assert!(implemented.borrow().contains(&Value::String("net".into())));
        assert!(implemented.borrow().contains(&Value::String("web".into())));
        assert!(implemented.borrow().contains(&Value::String("ai".into())));

        let info = run("module_info(\"web\")\n").unwrap();
        let Value::Dict(info) = info else { panic!("expected module info dictionary"); };
        assert_eq!(info.borrow().get("implemented"), Some(&Value::Boolean(true)));
        assert_eq!(info.borrow().get("namespace"), Some(&Value::String("web".into())));
    }

    #[test]
    fn module_registry_validates_arguments_and_unknown_namespaces() {
        assert!(run("modules(1)\n").unwrap_err().message.contains("expects no arguments"));
        assert!(run("module_info()\n").unwrap_err().message.contains("exactly one"));
        assert!(run("module_info(1)\n").unwrap_err().message.contains("must be a string"));
        assert!(run("module_info(\"missing\")\n").unwrap_err().message.contains("unknown module namespace"));
    }

    #[test]
    fn reports_undefined_names() {
        assert!(run("unknown\n").unwrap_err().message.contains("undefined variable"));
    }
    #[test]
    fn annotated_function_parameters_are_checked_at_runtime() {
        assert_eq!(run("function add(value: Int) -> Int:\n    return value + 1\nadd(4)\n").unwrap(), Value::Integer(5));
        let error = run("function add(value: Int) -> Int:\n    return value + 1\nadd(\"four\")\n").unwrap_err();
        assert!(error.message.contains("parameter 'value' expects Int, found String"));
    }

    #[test]
    fn annotated_function_return_types_are_checked_at_runtime() {
        let error = run("function answer() -> Int:\n    return \"wrong\"\nanswer()\n").unwrap_err();
        assert!(error.message.contains("return type mismatch: expected Int, found String"));
        assert_eq!(run("function nothing() -> Unit:\n    return\nnothing()\n").unwrap(), Value::Nil);
    }

    #[test]
    fn generic_list_function_parameters_validate_elements() {
        assert_eq!(run("function first(values: List<Int>) -> Int:\n    return values[0]\nfirst([7, 8])\n").unwrap(), Value::Integer(7));
        let error = run("function first(values: List<Int>) -> Int:\n    return values[0]\nfirst([\"bad\"])\n").unwrap_err();
        assert!(error.message.contains("parameter 'values' expects List<Int>"));
    }

    #[test]
    fn mutable_reference_parameter_reassigns_the_callers_binding() {
        let source = "function increment(value: Int):\n    value = value + 1\nmut count = 40\nincrement(&mut count)\ncount\n";
        assert_eq!(run(source).unwrap(), Value::Integer(41));
    }

    #[test]
    fn mutable_reference_parameter_supports_repeated_mutations_and_nested_calls() {
        let source = "function increment(value: Int):\n    value = value + 1\nfunction twice(value: Int):\n    increment(&mut value)\n    increment(&mut value)\nmut count = 5\ntwice(&mut count)\ncount\n";
        assert_eq!(run(source).unwrap(), Value::Integer(7));
    }

    #[test]
    fn shared_reference_parameter_cannot_reassign_its_binding() {
        let source = "function set_value(value: Int):\n    value = 9\nlet count = 5\nset_value(&count)\n";
        assert!(run(source).unwrap_err().message.contains("cannot reassign shared reference parameter 'value'"));
    }

    #[test]
    fn mutable_reference_rejects_immutable_bindings_and_alias_conflicts() {
        let immutable = run("function increment(value: Int):\n    value = value + 1\nlet count = 5\nincrement(&mut count)\n").unwrap_err();
        assert!(immutable.message.contains("cannot mutably borrow immutable variable 'count'"));
        let alias = run("function combine(left: Int, right: Int):\n    left = left + right\nmut count = 5\ncombine(&mut count, &count)\n").unwrap_err();
        assert!(alias.message.contains("conflicting reference arguments"));
    }

    #[test]
    fn shared_reference_blocks_collection_mutators() {
        let list = run("function inspect(values: List):\n    push(values, 9)\nmut items = [1, 2]\ninspect(&items)\n").unwrap_err();
        assert!(list.message.contains("cannot mutate 'values' through a shared reference"));
        let pop = run("function inspect(values: List):\n    pop(values)\nmut items = [1, 2]\ninspect(&items)\n").unwrap_err();
        assert!(pop.message.contains("cannot mutate 'values' through a shared reference"));
        let dict = run("function inspect(values: Dict):\n    remove(values, \"key\")\nmut items = {\"key\": 1}\ninspect(&items)\n").unwrap_err();
        assert!(dict.message.contains("cannot mutate 'values' through a shared reference"));
    }

    #[test]
    fn shared_reference_blocks_nested_collection_mutation() {
        let assignment = run("function inspect(values: List):\n    values[0][0] = 8\nmut items = [[1]]\ninspect(&items)\n").unwrap_err();
        assert!(assignment.message.contains("cannot mutate 'values' through a shared reference"));
        let nested_push = run("function inspect(values: List):\n    push(values[0], 8)\nmut items = [[1]]\ninspect(&items)\n").unwrap_err();
        assert!(nested_push.message.contains("cannot pass a nested collection derived from a shared reference") || nested_push.message.contains("cannot mutate 'values' through a shared reference"));
    }

    #[test]
    fn shared_reference_permissions_survive_forwarding_and_cannot_be_upgraded() {
        let forwarded = run("function mutate(values: List):\n    push(values, 3)\nfunction forward(values: List):\n    mutate(values)\nmut items = [1]\nforward(&items)\n").unwrap_err();
        assert!(forwarded.message.contains("cannot mutate 'values' through a shared reference"));
        let upgrade = run("function upgrade(values: List):\n    mutate(&mut values)\nfunction mutate(values: List):\n    push(values, 3)\nmut items = [1]\nupgrade(&items)\n").unwrap_err();
        assert!(upgrade.message.contains("cannot upgrade shared reference 'values'"));
    }

    #[test]
    fn exclusive_reference_still_allows_collection_mutation() {
        let source = "function append(values: List):\n    push(values, 2)\nmut items = [1]\nappend(&mut items)\nitems[1]\n";
        assert_eq!(run(source).unwrap(), Value::Integer(2));
    }

    #[test]
    fn shared_reference_collections_cannot_escape_through_local_aliases_or_returns() {
        let alias = run("function inspect(values: List):\n    let alias = values\n    push(alias, 9)\nmut items = [1]\ninspect(&items)\n").unwrap_err();
        assert!(alias.message.contains("cannot store a collection derived from a shared reference"));
        let nested_alias = run("function inspect(values: List):\n    let alias = values[0]\n    push(alias, 9)\nmut items = [[1]]\ninspect(&items)\n").unwrap_err();
        assert!(nested_alias.message.contains("cannot store a collection derived from a shared reference"));
        let returned = run("function expose(values: List):\n    return values\nmut items = [1]\nlet alias = expose(&items)\n").unwrap_err();
        assert!(returned.message.contains("cannot return a collection derived from a shared reference"));
    }



    #[test]
    fn shared_reference_collections_cannot_escape_inside_aggregate_literals() {
        let list = run("function inspect(values: List):\n    let alias = [values]\n    push(alias, 9)\nmut items = [1]\ninspect(&items)\n").unwrap_err();
        assert!(list.message.contains("cannot store a collection derived from a shared reference"));
        let tuple = run("function inspect(values: List):\n    let alias = (values,)\n    push(alias[0], 9)\nmut items = [1]\ninspect(&items)\n").unwrap_err();
        assert!(tuple.message.contains("cannot store a collection derived from a shared reference"));
        let dict = run("function inspect(values: List):\n    let alias = {\"nested\": values}\n    push(alias[\"nested\"], 9)\nmut items = [1]\ninspect(&items)\n").unwrap_err();
        assert!(dict.message.contains("cannot store a collection derived from a shared reference"));
    }

    #[test]
    fn shared_reference_iteration_cannot_extract_nested_mutable_collections() {
        let error = run("function inspect(values: List):\n    for item in values:\n        push(item, 9)\nmut items = [[1]]\ninspect(&items)\n").unwrap_err();
        assert!(error.message.contains("cannot iterate mutable nested collections through a shared reference"));
        assert_eq!(run("function total(values: List):\n    mut sum = 0\n    for item in values:\n        sum = sum + item\n    return sum\nlet items = [1, 2, 3]\ntotal(&items)\n").unwrap(), Value::Integer(6));
    }

    #[test]
    fn http_redirect_does_not_forward_sensitive_headers_to_another_origin() {
        let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let destination_address = destination.local_addr().unwrap();
        let destination_server = std::thread::spawn(move || {
            let (mut stream, _) = destination.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                let count = stream.read(&mut byte).unwrap();
                assert_ne!(count, 0, "redirected request ended before headers");
                request.extend_from_slice(&byte[..count]);
                assert!(request.len() < 8192);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /private HTTP/1.1\r\n"));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            assert!(!request.to_ascii_lowercase().contains("cookie:"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });

        let source = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source_address = source.local_addr().unwrap();
        let source_server = std::thread::spawn(move || {
            let (mut stream, _) = source.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                let count = stream.read(&mut byte).unwrap();
                assert_ne!(count, 0, "initial request ended before headers");
                request.extend_from_slice(&byte[..count]);
                assert!(request.len() < 8192);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.to_ascii_lowercase().contains("authorization: bearer secret"));
            assert!(request.to_ascii_lowercase().contains("cookie: session=secret"));
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{destination_address}/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let source = format!(
            "web.http.get(\"http://{source_address}/start\", 3000, {{\"Authorization\": \"Bearer secret\", \"Cookie\": \"session=secret\"}})\n"
        );
        let result = run(&source).unwrap();
        let Value::Dict(result) = result else { panic!("expected HTTP response dictionary"); };
        assert_eq!(result.borrow().get("status"), Some(&Value::Integer(200)));
        assert_eq!(result.borrow().get("body"), Some(&Value::String("ok".into())));
        source_server.join().unwrap();
        destination_server.join().unwrap();
    }

    #[test]
    fn https_get_completes_a_verified_tls_handshake_and_http_exchange() {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};
        use std::sync::Arc;

        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let certificate: CertificateDer<'static> = certified.cert.der().clone();
        let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
        let mut roots = RootCertStore::empty();
        roots.add(certificate.clone()).unwrap();
        let server_config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], private_key)
            .unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let connection = ServerConnection::new(Arc::new(server_config)).unwrap();
            let mut tls = StreamOwned::new(connection, socket);
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                let count = tls.read(&mut byte).unwrap();
                assert_ne!(count, 0, "client closed before sending HTTP headers");
                request.extend_from_slice(&byte[..count]);
                assert!(request.len() < 8192, "request headers unexpectedly large");
            }
            assert!(request.starts_with(b"GET /tls-check HTTP/1.1\r\n"));
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nverified").unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        });

        let request = format!(
            "GET /tls-check HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
        );
        let response = tls_http_request_with_roots(
            "localhost",
            port,
            &request,
            Duration::from_secs(3),
            roots,
        ).unwrap();
        let Value::Dict(parsed) = parse_http_response(&response).unwrap() else {
            panic!("expected parsed HTTP response");
        };
        assert_eq!(parsed.borrow().get("status"), Some(&Value::Integer(200)));
        assert_eq!(parsed.borrow().get("body"), Some(&Value::String("verified".into())));
        server.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn interpreter_host_bridge_invokes_validated_native_c_scalars() {
        let interpreter = Interpreter::new();
        let integer = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "abs", &["CInt"], "CInt",
        ).unwrap();
        let result = unsafe {
            interpreter.invoke_c_function(&integer, &[Value::Integer(-29)])
        }.unwrap();
        assert_eq!(result, Value::Integer(29));

        let floating = crate::c_abi::CFunctionDeclaration::new(
            "C", "libm.so.6", "cos", &["CDouble"], "CDouble",
        ).unwrap();
        let result = unsafe {
            interpreter.invoke_c_function(&floating, &[Value::Float(0.0)])
        }.unwrap();
        assert_eq!(result, Value::Float(1.0));

        assert!(unsafe {
            interpreter.invoke_c_function(&integer, &[Value::Float(2.0)])
        }.is_err());
        assert!(unsafe {
            interpreter.invoke_c_function(&integer, &[Value::Integer(i64::MAX)])
        }.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mosh_source_calls_registered_native_c_functions() {
        let mut vm = Interpreter::new();
        let abs = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "abs", &["CInt"], "CInt",
        ).unwrap();
        unsafe { vm.register_c_function("native_abs", abs) }.unwrap();
        let source = "native_abs(-41)\n";
        let program = parse(&tokenize(source).unwrap()).unwrap();
        assert_eq!(vm.execute(&program).unwrap(), Value::Integer(41));

        let cos = crate::c_abi::CFunctionDeclaration::new(
            "C", "libm.so.6", "cos", &["CDouble"], "CDouble",
        ).unwrap();
        unsafe { vm.register_c_function("native_cos", cos) }.unwrap();
        let source = "native_cos(0.0)\n";
        let program = parse(&tokenize(source).unwrap()).unwrap();
        assert_eq!(vm.execute(&program).unwrap(), Value::Float(1.0));

        let power = crate::c_abi::CFunctionDeclaration::new(
            "C", "libm.so.6", "pow", &["CDouble", "CDouble"], "CDouble",
        ).unwrap();
        unsafe { vm.register_c_function("native_pow", power) }.unwrap();
        let source = "native_pow(2.0, 5.0)\n";
        let program = parse(&tokenize(source).unwrap()).unwrap();
        assert_eq!(vm.execute(&program).unwrap(), Value::Float(32.0));
    }

    #[test]
    fn interpreter_rejects_wrong_native_c_argument_types_before_calling_library() {
        let mut vm = Interpreter::new();
        let abs = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "abs", &["CInt"], "CInt",
        ).unwrap();
        unsafe { vm.register_c_function("native_abs", abs) }.unwrap();
        let program = parse(&tokenize("native_abs(1.5)\n").unwrap()).unwrap();
        let error = vm.execute(&program).unwrap_err();
        assert!(error.message.contains("native function type check failed"));
        assert!(error.message.contains("expected Int"));
    }

    #[test]
    fn native_c_registration_rejects_duplicate_and_unsupported_signatures() {
        let mut vm = Interpreter::new();
        let abs = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "abs", &["CInt"], "CInt",
        ).unwrap();
        unsafe { vm.register_c_function("native_abs", abs.clone()) }.unwrap();
        assert!(unsafe { vm.register_c_function("native_abs", abs) }.unwrap_err().contains("already registered"));
        let no_args = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "getpid", &[], "CInt",
        ).unwrap();
        assert!(unsafe { vm.register_c_function("native_pid", no_args) }.unwrap_err().contains("currently support"));
        let bad_name = crate::c_abi::CFunctionDeclaration::new(
            "C", "libc.so.6", "abs", &["CInt"], "CInt",
        ).unwrap();
        assert!(unsafe { vm.register_c_function("not-valid", bad_name) }.unwrap_err().contains("valid identifier"));
    }

}
