use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::lexer::{Span, TokenKind};
use crate::parser::{Expr, Program, Stmt, TypeExpr};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Type {
    Int,
    Float,
    Bool,
    String,
    List,
    ListOf(Box<Type>),
    Dict,
    DictOf(Box<Type>, Box<Type>),
    Tuple,
    TupleOf(Vec<Type>),
    SharedRef(Box<Type>),
    MutableRef(Box<Type>),
    Unit,
    Unknown,
}

impl Type {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "Int" => Some(Self::Int),
            "Float" => Some(Self::Float),
            "Bool" => Some(Self::Bool),
            "String" => Some(Self::String),
            "List" => Some(Self::List),
            "Dict" => Some(Self::Dict),
            "Tuple" => Some(Self::Tuple),
            "Unit" => Some(Self::Unit),
            _ => None,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int => f.write_str("Int"),
            Self::Float => f.write_str("Float"),
            Self::Bool => f.write_str("Bool"),
            Self::String => f.write_str("String"),
            Self::List => f.write_str("List"),
            Self::ListOf(element) => write!(f, "List<{element}>"),
            Self::Dict => f.write_str("Dict"),
            Self::DictOf(key, value) => write!(f, "Dict<{key}, {value}>"),
            Self::Tuple => f.write_str("Tuple"),
            Self::TupleOf(elements) => {
                f.write_str("Tuple<")?;
                for (index, element) in elements.iter().enumerate() {
                    if index > 0 { f.write_str(", ")?; }
                    write!(f, "{element}")?;
                }
                f.write_str(">")
            }
            Self::SharedRef(inner) => write!(f, "&{inner}"),
            Self::MutableRef(inner) => write!(f, "&mut {inner}"),
            Self::Unit => f.write_str("Unit"),
            Self::Unknown => f.write_str("an unknown type"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}:{}",
            self.message, self.span.line, self.span.column
        )
    }
}
impl std::error::Error for TypeError {}

#[derive(Debug, Clone)]
struct FunctionType {
    parameters: Vec<Type>,
    result: Type,
}

#[derive(Debug, Clone)]
struct Variable {
    ty: Type,
    mutable: bool,
}

#[derive(Debug, Default)]
struct Scope {
    variables: HashMap<String, Variable>,
}

#[derive(Debug, Default)]
struct Checker {
    scopes: Vec<Scope>,
    functions: HashMap<String, FunctionType>,
    errors: Vec<TypeError>,
    return_types: Vec<Type>,
    reference_parameters: Vec<HashMap<String, (bool, Option<String>)>>,
    return_reference_lifetimes: Vec<Option<String>>,
    import_aliases: HashSet<String>,
}

pub fn check(program: &Program) -> Result<(), Vec<TypeError>> {
    check_with_c_functions(program, &[])
}

/// Type-check a Mosh program with externally registered C function signatures.
/// Only signatures supported by the current interpreter bridge are accepted.
pub fn check_with_c_functions(
    program: &Program,
    c_functions: &[(String, crate::c_abi::CFunctionDeclaration)],
) -> Result<(), Vec<TypeError>> {
    use crate::c_abi::CAbiType;
    let mut checker = Checker::default();
    checker.push_scope();

    let synthetic_span = Span {
        start: 0, end: 0, line: 1, column: 1, end_line: 1, end_column: 1,
    };
    for (name, declaration) in c_functions {
        let parameters = match declaration.signature.parameters.as_slice() {
            [CAbiType::Int] => vec![Type::Int],
            [CAbiType::Double] => vec![Type::Float],
            [CAbiType::Double, CAbiType::Double] => vec![Type::Float, Type::Float],
            _ => {
                checker.error(
                    format!("C function '{name}' uses a signature not supported by the Mosh type checker"),
                    synthetic_span,
                );
                continue;
            }
        };
        let result = match declaration.signature.result {
            CAbiType::Int => Type::Int,
            CAbiType::Double => Type::Float,
            _ => {
                checker.error(
                    format!("C function '{name}' has a return type not supported by the Mosh type checker"),
                    synthetic_span,
                );
                continue;
            }
        };
        if checker.functions.contains_key(name) {
            checker.error(
                format!("duplicate function type declaration for '{name}'"),
                synthetic_span,
            );
        } else {
            checker.functions.insert(name.clone(), FunctionType { parameters, result });
        }
    }

    // Function signatures are collected first, matching module-level
    // forward-reference and mutual-recursion name resolution.
    for statement in &program.statements {
        if let Stmt::Function {
            name,
            params,
            return_type,
            span,
            ..
        } = statement
        {
            let parameters = params
                .iter()
                .filter_map(|parameter| {
                    checker
                        .resolve_type(&parameter.ty)
                        .map(|ty| (parameter.name.clone(), ty))
                })
                .collect::<Vec<_>>();
            let result = return_type
                .as_ref()
                .map(|ty| checker.resolve_type(ty))
                .unwrap_or(Some(Type::Unit))
                ;
            if parameters.len() == params.len() {
                if let Some(result) = result {
                    if checker.functions.contains_key(name) {
                        checker.error(
                            format!("duplicate function type declaration for '{name}'"),
                            *span,
                        );
                    } else {
                        checker.functions.insert(
                            name.clone(),
                            FunctionType {
                                parameters: parameters.into_iter().map(|(_, ty)| ty).collect(),
                                result,
                            },
                        );
                    }
                }
            }
        }
    }

    for statement in &program.statements {
        checker.statement(statement);
    }

    if let Err(ownership_errors) = crate::source_ownership::check_program(program) {
        checker.errors.extend(ownership_errors.into_iter().map(|error| TypeError {
            message: error.message,
            span: error.span,
        }));
    }

    if checker.errors.is_empty() {
        Ok(())
    } else {
        Err(checker.errors)
    }
}

fn argument_compatible(actual: &Type, expected: &Type) -> bool {
    if type_compatible(actual, expected) { return true; }
    // Preserve Mosh's pre-contract call-scoped borrow behavior for legacy
    // value parameters. New reference contracts remain strict in the other
    // direction: a value cannot satisfy an expected &T or &mut T parameter.
    match actual {
        Type::SharedRef(inner) | Type::MutableRef(inner)
            if !matches!(expected, Type::SharedRef(_) | Type::MutableRef(_)) =>
                type_compatible(inner, expected),
        _ => false,
    }
}

fn type_compatible(actual: &Type, expected: &Type) -> bool {
    if actual == &Type::Unknown || actual == expected { return true; }
    match (actual, expected) {
        (Type::MutableRef(actual), Type::SharedRef(expected))
        | (Type::SharedRef(actual), Type::SharedRef(expected))
        | (Type::MutableRef(actual), Type::MutableRef(expected)) => type_compatible(actual, expected),
        (Type::ListOf(_), Type::List) | (Type::DictOf(_, _), Type::Dict) | (Type::TupleOf(_), Type::Tuple) => true,
        (Type::ListOf(actual), Type::ListOf(expected)) => type_compatible(actual, expected),
        (Type::DictOf(actual_key, actual_value), Type::DictOf(expected_key, expected_value)) =>
            type_compatible(actual_key, expected_key) && type_compatible(actual_value, expected_value),
        (Type::TupleOf(actual), Type::TupleOf(expected)) =>
            actual.len() == expected.len() && actual.iter().zip(expected).all(|(a, e)| type_compatible(a, e)),
        _ => false,
    }
}

/// Parse a complete type expression, splitting generic arguments only at
/// their own nesting depth. This keeps List<Dict<String, List<Int>>> intact.
fn type_contains_reference(ty: &Type) -> bool {
    match ty {
        Type::SharedRef(_) | Type::MutableRef(_) => true,
        Type::ListOf(element) => type_contains_reference(element),
        Type::DictOf(key, value) => type_contains_reference(key) || type_contains_reference(value),
        Type::TupleOf(elements) => elements.iter().any(type_contains_reference),
        _ => false,
    }
}

fn parse_type_name(source: &str) -> Result<Type, String> {
    let source = source.trim();
    if let Some((_, mutable, inner)) = crate::parser::reference_type_parts(source) {
        let inner = Box::new(parse_type_name(inner)?);
        return Ok(if mutable { Type::MutableRef(inner) } else { Type::SharedRef(inner) });
    }
    let Some(open) = source.find('<') else {
        return Type::from_name(source)
            .ok_or_else(|| format!("unknown type '{source}'; expected Int, Float, Bool, String, List, Dict, Tuple, or Unit"));
    };
    if !source.ends_with('>') {
        return Err(format!("malformed generic type '{source}': expected closing '>'"));
    }
    let base = source[..open].trim();
    let inner = &source[open + 1..source.len() - 1];
    let mut arguments = Vec::new();
    let mut depth = 0usize;
    let mut begin = 0usize;
    for (index, character) in inner.char_indices() {
        match character {
            '<' => depth += 1,
            '>' => {
                if depth == 0 {
                    return Err(format!("malformed generic type '{source}': unexpected '>'"));
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                let part = inner[begin..index].trim();
                if part.is_empty() {
                    return Err(format!("malformed generic type '{source}': empty type argument"));
                }
                arguments.push(part);
                begin = index + character.len_utf8();
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(format!("malformed generic type '{source}': unclosed nested type"));
    }
    let last = inner[begin..].trim();
    if !last.is_empty() {
        arguments.push(last);
    } else {
        return Err(format!("malformed generic type '{source}': empty type argument"));
    }

    let constructor = Type::from_name(base)
        .ok_or_else(|| format!("unknown type '{base}'; expected Int, Float, Bool, String, List, Dict, Tuple, or Unit"))?;
    let expected = match constructor {
        Type::List => Some(1usize),
        Type::Dict => Some(2usize),
        Type::Tuple => None,
        _ => Some(0usize),
    };
    if let Some(expected) = expected {
        if arguments.len() != expected {
            return Err(format!("type '{base}' expects {expected} type argument(s), found {}", arguments.len()));
        }
    } else if arguments.is_empty() {
        return Err("Tuple requires at least one element type argument".into());
    }

    let resolved = arguments.iter().map(|argument| parse_type_name(argument)).collect::<Result<Vec<_>, _>>()?;
    match constructor {
        Type::List => Ok(Type::ListOf(Box::new(resolved.into_iter().next().expect("List arity checked")))),
        Type::Dict => {
            let mut types = resolved.into_iter();
            Ok(Type::DictOf(Box::new(types.next().expect("Dict key arity checked")), Box::new(types.next().expect("Dict value arity checked"))))
        }
        Type::Tuple => Ok(Type::TupleOf(resolved)),
        _ => Err(format!("type '{base}' does not accept generic arguments")),
    }
}

impl Checker {
    fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }
    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.errors.push(TypeError {
            message: message.into(),
            span,
        });
    }

    fn resolve_type(&mut self, syntax: &TypeExpr) -> Option<Type> {
        match parse_type_name(&syntax.name) {
            Ok(ty) => {
                let inner_has_reference = match &ty {
                    Type::SharedRef(inner) | Type::MutableRef(inner) => type_contains_reference(inner),
                    other => type_contains_reference(other),
                };
                if inner_has_reference {
                    self.error("references cannot be nested inside aggregate types", syntax.span);
                    None
                } else { Some(ty) }
            }
            Err(message) => {
                self.error(message, syntax.span);
                None
            }
        }
    }

    fn lookup(&self, name: &str) -> Option<Variable> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.variables.get(name).cloned())
    }

    fn refine_empty_list_binding(&mut self, name: &str, value_type: &Type, span: Span) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(variable) = scope.variables.get_mut(name) {
                match &variable.ty {
                    Type::ListOf(element) if **element == Type::Unknown => {
                        variable.ty = Type::ListOf(Box::new(value_type.clone()));
                    }
                    Type::ListOf(element) => {
                        if !type_compatible(value_type, element) {
                            self.errors.push(TypeError {
                                message: format!("push() value type mismatch: expected {element}, found {value_type}"),
                                span,
                            });
                        }
                    }
                    Type::List => {}
                    other => self.errors.push(TypeError {
                        message: format!("push() expects a List, found {other}"),
                        span,
                    }),
                }
                return;
            }
        }
    }

    fn refine_empty_dictionary_binding(
        &mut self,
        name: &str,
        key_type: &Type,
        value_type: &Type,
        span: Span,
    ) {
        let mut diagnostic = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(variable) = scope.variables.get_mut(name) {
                match &mut variable.ty {
                    Type::DictOf(expected_key, expected_value) => {
                        if **expected_key == Type::Unknown {
                            **expected_key = key_type.clone();
                        } else if !type_compatible(key_type, expected_key) {
                            diagnostic = Some(format!(
                                "dictionary key assignment type mismatch: expected {expected_key}, found {key_type}"
                            ));
                        }
                        if **expected_value == Type::Unknown {
                            **expected_value = value_type.clone();
                        } else if !type_compatible(value_type, expected_value) {
                            diagnostic = Some(format!(
                                "dictionary value assignment type mismatch: expected {expected_value}, found {value_type}"
                            ));
                        }
                    }
                    Type::Dict => {}
                    other => {
                        diagnostic = Some(format!("indexed dictionary assignment expects a Dict, found {other}"));
                    }
                }
                break;
            }
        }
        if let Some(message) = diagnostic {
            self.error(message, span);
        }
    }

    fn define(&mut self, name: &str, variable: Variable, span: Span) {
        let duplicate = self
            .scopes
            .last()
            .expect("checker always has a scope")
            .variables
            .contains_key(name);
        if duplicate {
            self.error(format!("duplicate typed binding '{name}'"), span);
        } else {
            self.scopes
                .last_mut()
                .expect("checker always has a scope")
                .variables
                .insert(name.to_owned(), variable);
        }
    }

    fn expect_type(&mut self, actual: Type, expected: Type, span: Span, context: &str) {
        if !type_compatible(&actual, &expected) {
            self.error(
                format!("{context}: expected {expected}, found {actual}"),
                span,
            );
        }
    }

    fn statement(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Import { alias, span, .. } => {
                if !self.import_aliases.insert(alias.clone()) {
                    self.error(format!("duplicate import alias '{alias}'"), *span);
                }
            }
            Stmt::Function {
                name,
                params,
                return_type,
                body,
                span,
            } => {
                let result = return_type
                    .as_ref()
                    .and_then(|ty| self.resolve_type(ty))
                    .unwrap_or(Type::Unit);
                let signature = self.functions.get(name).cloned();
                self.push_scope();
                self.return_types.push(result.clone());
                let return_lifetime = return_type.as_ref()
                    .and_then(|ty| crate::parser::reference_type_parts(&ty.name))
                    .and_then(|(lifetime, _, _)| lifetime.map(str::to_owned));
                if let Some(lifetime) = return_lifetime.as_deref() {
                    let has_origin = params.iter().any(|parameter| {
                        crate::parser::reference_type_parts(&parameter.ty.name)
                            .and_then(|(candidate, _, _)| candidate)
                            == Some(lifetime)
                    });
                    if !has_origin {
                        self.error(format!("return lifetime '{lifetime} is not declared by any reference parameter"), return_type.as_ref().unwrap().span);
                    }
                }
                self.return_reference_lifetimes.push(return_lifetime);
                self.reference_parameters.push(params.iter().filter_map(|parameter| {
                    crate::parser::reference_type_parts(&parameter.ty.name).map(|(lifetime, mutable, _)| {
                        (parameter.name.clone(), (mutable, lifetime.map(str::to_owned)))
                    })
                }).collect());
                for (index, parameter) in params.iter().enumerate() {
                    if let Some(ty) = self.resolve_type(&parameter.ty) {
                        if let Some(sig) = &signature {
                            if sig.parameters.get(index).cloned() != Some(ty.clone()) {
                                self.error(
                                    format!(
                                        "internal signature mismatch for parameter '{}'",
                                        parameter.name
                                    ),
                                    parameter.span,
                                );
                            }
                        }
                        let (value_type, mutable) = match ty {
                            Type::SharedRef(inner) => (*inner, false),
                            Type::MutableRef(inner) => (*inner, true),
                            other => (other, true),
                        };
                        self.define(
                            &parameter.name,
                            Variable { ty: value_type, mutable },
                            parameter.span,
                        );
                    }
                }
                for child in body {
                    self.statement(child);
                }
                if result != Type::Unit && !block_guarantees_return(body) {
                    self.error(
                        format!("function '{name}' may finish without returning {result}"),
                        *span,
                    );
                }
                self.reference_parameters.pop();
                self.return_reference_lifetimes.pop();
                self.return_types.pop();
                self.pop_scope();
                let _ = span;
            }
            Stmt::Let {
                name,
                mutable,
                ty,
                value,
                span,
            } => {
                let annotation = ty.as_ref().and_then(|syntax| self.resolve_type(syntax)).and_then(|resolved| {
                    if matches!(resolved, Type::SharedRef(_) | Type::MutableRef(_)) {
                        self.error("references may only be declared as function parameter types", ty.as_ref().expect("reference annotation exists").span);
                        None
                    } else { Some(resolved) }
                });
                let inferred = value.as_ref().map(|expr| self.expression(expr));
                let final_type = match (annotation, inferred) {
                    (Some(expected), Some(actual)) => {
                        self.expect_type(
                            actual,
                            expected.clone(),
                            value.as_ref().map(expr_span).unwrap_or(*span),
                            "initializer type mismatch",
                        );
                        expected
                    }
                    (Some(expected), None) => expected,
                    (None, Some(actual)) => actual,
                    (None, None) => Type::Unknown,
                };
                if type_contains_reference(&final_type) {
                    self.error("references cannot be stored in local variables; pass the returned reference directly to a call", *span);
                }
                self.define(
                    name,
                    Variable {
                        ty: final_type,
                        mutable: *mutable,
                    },
                    *span,
                );
            }
            Stmt::Return { value, span } => {
                let expected = self.return_types.last().cloned();
                if let Some(expected @ (Type::SharedRef(_) | Type::MutableRef(_))) = expected {
                    let returned_parameter = value.as_ref().and_then(|expr| match expr {
                        Expr::Identifier { name, .. } if self.reference_parameters.last().is_some_and(|names| names.contains_key(name)) => Some(name),
                        _ => None,
                    });
                    if let Some(name) = returned_parameter {
                        let actual = self.lookup(name).map(|variable| variable.ty).unwrap_or(Type::Unknown);
                        let requires_mutable = matches!(expected, Type::MutableRef(_));
                        let (source_is_mutable, source_lifetime) = self.reference_parameters.last()
                            .and_then(|params| params.get(name)).cloned().unwrap_or((false, None));
                        if requires_mutable && !source_is_mutable {
                            self.error("cannot return &mut from a shared reference parameter", *span);
                        }
                        if let Some(required_lifetime) = self.return_reference_lifetimes.last().and_then(Option::as_deref) {
                            if source_lifetime.as_deref() != Some(required_lifetime) {
                                self.error(format!("returned reference does not satisfy lifetime '{required_lifetime}"), *span);
                            }
                        }
                        let inner = match expected { Type::SharedRef(inner) | Type::MutableRef(inner) => *inner, _ => unreachable!() };
                        self.expect_type(actual, inner, *span, "returned reference target type mismatch");
                    } else {
                        let actual = value.as_ref().map(|expr| self.expression(expr)).unwrap_or(Type::Unit);
                        self.expect_type(actual, expected, *span, "return type mismatch; reference must originate from a reference parameter");
                    }
                } else {
                    let actual = value.as_ref().map(|expr| self.expression(expr)).unwrap_or(Type::Unit);
                    if let Some(expected) = expected {
                        self.expect_type(actual, expected, *span, "return type mismatch");
                    }
                }
            }
            Stmt::Raise { value, .. } => { let _ = self.expression(value); }
            Stmt::Try { body, catch_name, catch_body, span } => {
                self.block(body);
                self.push_scope();
                self.define(catch_name, Variable { ty: Type::String, mutable: false }, *span);
                for child in catch_body { self.statement(child); }
                self.pop_scope();
            }
            Stmt::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                let actual = self.expression(condition);
                self.expect_type(
                    actual,
                    Type::Bool,
                    expr_span(condition),
                    "if condition must be Bool",
                );
                self.block(then_body);
                if let Some(body) = else_body {
                    self.block(body);
                }
            }
            Stmt::While {
                condition, body, ..
            } => {
                let actual = self.expression(condition);
                self.expect_type(
                    actual,
                    Type::Bool,
                    expr_span(condition),
                    "while condition must be Bool",
                );
                self.block(body);
            }
            Stmt::For {
                name,
                iterable,
                body,
                span,
            } => {
                let iterable_type = self.expression(iterable);
                let loop_type = match iterable_type {
                    Type::ListOf(element) => *element,
                    Type::DictOf(key, _) => *key,
                    Type::TupleOf(elements) => {
                        if let Some(first) = elements.first() {
                            if elements.iter().all(|element| element == first) { first.clone() } else { Type::Unknown }
                        } else { Type::Unknown }
                    }
                    Type::String => Type::String,
                    Type::List | Type::Tuple | Type::Dict | Type::Unknown => Type::Unknown,
                    other => {
                        self.error(
                            format!("for loop requires a List, Tuple, Dict, or String iterable, found {other}"),
                            expr_span(iterable),
                        );
                        Type::Unknown
                    }
                };
                self.push_scope();
                self.define(
                    name,
                    Variable {
                        ty: loop_type,
                        mutable: false,
                    },
                    *span,
                );
                for child in body {
                    self.statement(child);
                }
                self.pop_scope();
            }
            Stmt::Assign {
                target,
                value,
                span,
            } => {
                let actual = self.expression(value);
                if let Expr::Identifier {
                    name,
                    span: target_span,
                } = target
                {
                    match self.lookup(name) {
                        Some(variable) => {
                            if !variable.mutable {
                                self.error(
                                    format!("cannot assign to immutable binding '{name}'"),
                                    *target_span,
                                );
                            }
                            self.expect_type(
                                actual,
                                variable.ty,
                                *span,
                                "assignment type mismatch",
                            );
                        }
                        None => {}
                    }
                } else if let Expr::Index { object, index, span: index_span } = target {
                    let object_type = self.expression(object);
                    let index_type = self.expression(index);
                    match object_type {
                        Type::ListOf(element_type) => {
                            self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                            self.expect_type(actual, *element_type, *span, "list element assignment type mismatch");
                        }
                        Type::DictOf(key_type, value_type) => {
                            if let Expr::Identifier { name, .. } = object.as_ref() {
                                if *key_type == Type::Unknown || *value_type == Type::Unknown {
                                    self.refine_empty_dictionary_binding(name, &index_type, &actual, *span);
                                } else {
                                    self.expect_type(index_type, *key_type, expr_span(index), "dictionary key type mismatch");
                                    self.expect_type(actual, *value_type, *span, "dictionary value assignment type mismatch");
                                }
                            } else {
                                self.expect_type(index_type, *key_type, expr_span(index), "dictionary key type mismatch");
                                self.expect_type(actual, *value_type, *span, "dictionary value assignment type mismatch");
                            }
                        }
                        Type::TupleOf(elements) => {
                            self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                            if let Expr::Integer { value, .. } = index.as_ref() {
                                if let Some(expected) = value.parse::<usize>().ok().and_then(|position| elements.get(position)) {
                                    self.expect_type(actual, expected.clone(), *index_span, "tuple element assignment type mismatch");
                                }
                            }
                        }
                        Type::List | Type::Tuple => {
                            self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                        }
                        Type::Dict => {}
                        other => self.error(format!("cannot assign through an index on {other}"), *index_span),
                    }
                } else {
                    let _ = self.expression(target);
                }
            }
            Stmt::Expression { expression, .. } => {
                self.expression(expression);
            }
        }
    }

    fn block(&mut self, statements: &[Stmt]) {
        self.push_scope();
        for statement in statements {
            self.statement(statement);
        }
        self.pop_scope();
    }

    fn expression(&mut self, expression: &Expr) -> Type {
        match expression {
            Expr::Integer { .. } => Type::Int,
            Expr::Float { .. } => Type::Float,
            Expr::String { .. } => Type::String,
            Expr::Boolean { .. } => Type::Bool,
            Expr::List { elements, .. } => {
                let mut element_type = None;
                for element in elements {
                    let actual = self.expression(element);
                    if actual != Type::Unknown {
                        if let Some(expected) = &element_type {
                            if !type_compatible(&actual, expected) || !type_compatible(expected, &actual) {
                                self.error(format!("list elements must have one consistent type, found {expected} and {actual}"), expr_span(element));
                            }
                        } else { element_type = Some(actual); }
                    }
                }
                Type::ListOf(Box::new(element_type.unwrap_or(Type::Unknown)))
            }
            Expr::Dict { entries, .. } => {
                let mut key_type = None;
                let mut value_type = None;
                for (key, value) in entries {
                    let actual_key = self.expression(key);
                    let actual_value = self.expression(value);
                    if actual_key != Type::Unknown {
                        if let Some(expected) = &key_type {
                            if !type_compatible(&actual_key, expected) || !type_compatible(expected, &actual_key) {
                                self.error(format!("dictionary keys must have one consistent type, found {expected} and {actual_key}"), expr_span(key));
                            }
                        } else { key_type = Some(actual_key); }
                    }
                    if actual_value != Type::Unknown {
                        if let Some(expected) = &value_type {
                            if !type_compatible(&actual_value, expected) || !type_compatible(expected, &actual_value) {
                                self.error(format!("dictionary values must have one consistent type, found {expected} and {actual_value}"), expr_span(value));
                            }
                        } else { value_type = Some(actual_value); }
                    }
                }
                Type::DictOf(
                    Box::new(key_type.unwrap_or(Type::Unknown)),
                    Box::new(value_type.unwrap_or(Type::Unknown)),
                )
            }
            Expr::Tuple { elements, .. } => {
                Type::TupleOf(elements.iter().map(|element| self.expression(element)).collect())
            }
            Expr::Identifier { name, .. } => match self.lookup(name) {
                Some(variable) => variable.ty,
                None => Type::Unknown,
            },
            Expr::Unary {
                operator,
                operand,
                span,
            } => {
                let operand_type = self.expression(operand);
                match operator {
                    TokenKind::Minus
                        if matches!(&operand_type, Type::Int | Type::Float | Type::Unknown) =>
                    {
                        operand_type
                    }
                    TokenKind::Bang
                        if operand_type == Type::Bool || operand_type == Type::Unknown =>
                    {
                        Type::Bool
                    }
                    TokenKind::Ampersand => Type::SharedRef(Box::new(operand_type)),
                    TokenKind::Mut => {
                        if let Expr::Identifier { name, .. } = operand.as_ref() {
                            if self.lookup(name).is_some_and(|variable| !variable.mutable) {
                                self.error(format!("cannot mutably borrow immutable binding '{name}'"), *span);
                            }
                        }
                        Type::MutableRef(Box::new(operand_type))
                    },
                    TokenKind::Minus => {
                        self.error(
                            format!("unary '-' requires a numeric operand, found {operand_type}"),
                            *span,
                        );
                        Type::Unknown
                    }
                    TokenKind::Bang => {
                        self.error(format!("'!' requires Bool, found {operand_type}"), *span);
                        Type::Unknown
                    }
                    _ => {
                        self.error("pointer dereference is not part of the primitive type-checking milestone", *span);
                        Type::Unknown
                    }
                }
            }
            Expr::Binary {
                left,
                operator,
                right,
                span,
            } => {
                let lhs = self.expression(left);
                let rhs = self.expression(right);
                self.binary_type(lhs, operator, rhs, *span)
            }
            Expr::Call {
                callee,
                arguments,
                span,
            } => {
                if is_std_stats_call(callee) {
                    for argument in arguments { self.expression(argument); }
                    return Type::Float;
                }
                if let Some(name) = std_module_builtin_call(callee) {
                    let synthetic = Expr::Call {
                        callee: Box::new(Expr::Identifier { name: name.to_owned(), span: expr_span(callee) }),
                        arguments: arguments.clone(),
                        span: *span,
                    };
                    return self.expression(&synthetic);
                }
                if let Expr::Identifier {
                    name,
                    span: callee_span,
                } = callee.as_ref()
                {
                    if crate::builtins::is_builtin(name) {
                        let argument_types = arguments.iter().map(|argument| self.expression(argument)).collect::<Vec<_>>();
                        let arity = |checker: &mut Checker, expected: usize| {
                            if arguments.len() != expected {
                                checker.error(
                                    format!("{name}() expects {expected} argument(s), found {}", arguments.len()),
                                    *span,
                                );
                            }
                        };
                        return match name.as_str() {
                            "push" => {
                                arity(self, 2);
                                if let (Some(collection), Some(value)) = (argument_types.first(), argument_types.get(1)) {
                                    if let (Some(Expr::Identifier { name, .. }), Some(value)) = (arguments.first(), argument_types.get(1)) {
                                        if matches!(collection, Type::ListOf(element) if **element == Type::Unknown) {
                                            self.refine_empty_list_binding(name, value, *span);
                                        } else {
                                            match collection {
                                                Type::ListOf(element) => self.expect_type(value.clone(), *element.clone(), *span, "push() value type mismatch"),
                                                Type::List => {},
                                                other => self.error(format!("push() expects a List, found {other}"), *span),
                                            }
                                        }
                                    } else {
                                        match collection {
                                            Type::ListOf(element) => self.expect_type(value.clone(), *element.clone(), *span, "push() value type mismatch"),
                                            Type::List => {},
                                            other => self.error(format!("push() expects a List, found {other}"), *span),
                                        }
                                    }
                                }
                                Type::Unit
                            }
                            "pop" => {
                                arity(self, 1);
                                match argument_types.first() {
                                    Some(Type::ListOf(element)) => *element.clone(),
                                    Some(Type::List) => Type::Unknown,
                                    Some(other) => { self.error(format!("pop() expects a List, found {other}"), *span); Type::Unknown }
                                    None => Type::Unknown,
                                }
                            }
                            "keys" => {
                                arity(self, 1);
                                match argument_types.first() {
                                    Some(Type::DictOf(key, _)) => {
                                        self.expect_type(*key.clone(), Type::String, *span, "keys() dictionary key type mismatch");
                                        Type::ListOf(Box::new(Type::String))
                                    }
                                    Some(Type::Dict) => Type::ListOf(Box::new(Type::String)),
                                    Some(other) => { self.error(format!("keys() expects a Dict, found {other}"), *span); Type::Unknown }
                                    None => Type::Unknown,
                                }
                            }
                            "has_key" | "remove" => {
                                arity(self, 2);
                                if let Some(dictionary) = argument_types.first() {
                                    match dictionary {
                                        Type::DictOf(key, value) => {
                                            self.expect_type(*key.clone(), Type::String, *span, &format!("{name}() dictionary key type mismatch"));
                                            if let Some(actual_key) = argument_types.get(1) {
                                                self.expect_type(actual_key.clone(), Type::String, *span, &format!("{name}() key type mismatch"));
                                            }
                                            if name == "has_key" { Type::Bool } else { *value.clone() }
                                        }
                                        Type::Dict => {
                                            if let Some(actual_key) = argument_types.get(1) {
                                                self.expect_type(actual_key.clone(), Type::String, *span, &format!("{name}() key type mismatch"));
                                            }
                                            if name == "has_key" { Type::Bool } else { Type::Unknown }
                                        }
                                        other => { self.error(format!("{name}() expects a Dict, found {other}"), *span); Type::Unknown }
                                    }
                                } else { Type::Unknown }
                            }
                            "values" => {
                                arity(self, 1);
                                match argument_types.first() {
                                    Some(Type::DictOf(key, value)) => {
                                        self.expect_type(*key.clone(), Type::String, *span, "values() dictionary key type mismatch");
                                        Type::ListOf(value.clone())
                                    }
                                    Some(Type::Dict) => Type::List,
                                    Some(other) => { self.error(format!("values() expects a Dict, found {other}"), *span); Type::Unknown }
                                    None => Type::Unknown,
                                }
                            }
                            "sorted" | "reverse" => {
                                arity(self, 1);
                                match argument_types.first() {
                                    Some(Type::ListOf(element)) => {
                                        if name == "sorted" && !matches!(element.as_ref(), Type::Int | Type::Float | Type::String | Type::Unknown) {
                                            self.error(format!("sorted() elements must be numeric or String, found {element}"), *span);
                                        }
                                        Type::ListOf(element.clone())
                                    }
                                    Some(Type::TupleOf(elements)) => {
                                        let element = elements.first().cloned().unwrap_or(Type::Unknown);
                                        if elements.iter().any(|item| !type_compatible(item, &element) || !type_compatible(&element, item)) {
                                            if name == "sorted" { self.error("sorted() requires a homogeneous tuple", *span); }
                                        }
                                        if name == "sorted" && !matches!(&element, Type::Int | Type::Float | Type::String | Type::Unknown) {
                                            self.error(format!("sorted() elements must be numeric or String, found {element}"), *span);
                                        }
                                        Type::ListOf(Box::new(if elements.iter().all(|item| item == &element) { element } else { Type::Unknown }))
                                    }
                                    Some(Type::String) if name == "reverse" => Type::String,
                                    Some(Type::List) | Some(Type::Tuple) => Type::List,
                                    Some(other) => { self.error(format!("{name}() expects a List or Tuple{}", if name == "reverse" { " or String" } else { "" }), *span); Type::Unknown }
                                    None => Type::Unknown,
                                }
                            }
                            "split" => {
                                arity(self, 2);
                                for (index, actual) in argument_types.iter().take(2).enumerate() {
                                    self.expect_type(actual.clone(), Type::String, *span, if index == 0 { "split() source type mismatch" } else { "split() separator type mismatch" });
                                }
                                Type::ListOf(Box::new(Type::String))
                            }
                            "join" => {
                                arity(self, 2);
                                if let Some(collection) = argument_types.first() {
                                    self.expect_type(collection.clone(), Type::ListOf(Box::new(Type::String)), *span, "join() list type mismatch");
                                }
                                if let Some(separator) = argument_types.get(1) {
                                    self.expect_type(separator.clone(), Type::String, *span, "join() separator type mismatch");
                                }
                                Type::String
                            }
                            "len" => {
                                arity(self, 1);
                                if let Some(actual) = argument_types.first() {
                                    if !matches!(
                                        actual,
                                        Type::String
                                            | Type::List
                                            | Type::ListOf(_)
                                            | Type::Dict
                                            | Type::DictOf(_, _)
                                            | Type::Tuple
                                            | Type::TupleOf(_)
                                            | Type::Unknown
                                    ) {
                                        self.error(
                                            format!("len() expects a List, Dict, Tuple, or String, found {actual}"),
                                            *span,
                                        );
                                    }
                                }
                                Type::Int
                            }
                            "input" => { if arguments.len() > 1 { self.error(format!("input() accepts zero or one argument, found {}", arguments.len()), *span); } if let Some(prompt) = argument_types.first() { self.expect_type(prompt.clone(), Type::String, *span, "input() prompt type mismatch"); } Type::String }
                            "read_text" => { arity(self, 1); if let Some(path) = argument_types.first() { self.expect_type(path.clone(), Type::String, *span, "read_text() path type mismatch"); } Type::String }
                            "print" => Type::Unit,
                            "write_text" | "append_text" => {
                                arity(self, 2);
                                for actual in &argument_types { self.expect_type(actual.clone(), Type::String, *span, "file operation arguments must be String"); }
                                Type::Unit
                            }
                            "create_dir" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "create_dir() path type mismatch"); } Type::Unit }
                            "path_join" => {
                                if arguments.is_empty() { self.error("path_join() expects at least one argument", *span); }
                                for actual in &argument_types { self.expect_type(actual.clone(), Type::String, *span, "path_join() arguments must be String"); }
                                Type::String
                            }
                            "current_dir" => { arity(self, 0); Type::String }
                            "absolute_path" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "absolute_path() path type mismatch"); } Type::String }
                            "is_dir" | "is_file" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "path predicate argument type mismatch"); } Type::Bool }
                            "file_size" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "file_size() path type mismatch"); } Type::Int }
                            "list_dir" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "list_dir() path type mismatch"); } Type::ListOf(Box::new(Type::String)) }
                            "range" => {
                                if arguments.is_empty() || arguments.len() > 3 { self.error("range() expects one to three arguments", *span); }
                                for actual in &argument_types { self.expect_type(actual.clone(), Type::Int, *span, "range() arguments must be Int"); }
                                Type::ListOf(Box::new(Type::Int))
                            }
                            "sum" => { arity(self, 1); Type::Unknown }
                            "sqrt" => {
                                arity(self, 1);
                                if let Some(actual) = argument_types.first() {
                                    if !matches!(actual, Type::Int | Type::Float | Type::Unknown) {
                                        self.error(format!("sqrt() argument must be numeric, found {actual}"), *span);
                                    }
                                }
                                Type::Float
                            }
                            "pow" => {
                                arity(self, 2);
                                for actual in &argument_types {
                                    if !matches!(actual, Type::Int | Type::Float | Type::Unknown) {
                                        self.error(format!("pow() arguments must be numeric, found {actual}"), *span);
                                    }
                                }
                                Type::Float
                            }
                            "min" | "max" => { if arguments.is_empty() { self.error(format!("{name}() expects at least one argument",), *span); } Type::Unknown }
                            "round" | "int" => { arity(self, 1); Type::Int }
                            "type" => { arity(self, 1); Type::String }
                            "file_exists" => { arity(self, 1); if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "file_exists() path type mismatch"); } Type::Bool }
                            "upper" | "lower" | "trim" | "trim_start" | "trim_end" => {
                                arity(self, 1);
                                if let Some(actual) = argument_types.first() { self.expect_type(actual.clone(), Type::String, *span, "string transformation argument type mismatch"); }
                                Type::String
                            }
                            "contains" | "starts_with" | "ends_with" => {
                                arity(self, 2);
                                for actual in &argument_types { self.expect_type(actual.clone(), Type::String, *span, "string predicate arguments must be String"); }
                                Type::Bool
                            }
                            "replace" => {
                                arity(self, 3);
                                for actual in &argument_types { self.expect_type(actual.clone(), Type::String, *span, "replace() arguments must be String"); }
                                Type::String
                            }
                            _ => Type::Unknown,
                        };
                    }
                    if let Some(signature) = self.functions.get(name).cloned() {
                        if arguments.len() != signature.parameters.len() {
                            self.error(
                                format!(
                                    "function '{name}' expects {} argument(s), found {}",
                                    signature.parameters.len(),
                                    arguments.len()
                                ),
                                *span,
                            );
                        }
                        for (index, argument) in arguments.iter().enumerate() {
                            let actual = self.expression(argument);
                            if let Some(expected) = signature.parameters.get(index).cloned() {
                                if !argument_compatible(&actual, &expected) {
                                    self.error(
                                        format!("argument {} to '{name}': expected {expected}, found {actual}", index + 1),
                                        expr_span(argument),
                                    );
                                }
                            }
                        }
                        signature.result
                    } else {
                        self.error(
                            format!("cannot determine function signature for '{name}'"),
                            *callee_span,
                        );
                        for argument in arguments {
                            self.expression(argument);
                        }
                        Type::Unknown
                    }
                } else if is_import_member_expression(callee, &self.import_aliases) {
                    for argument in arguments { self.expression(argument); }
                    Type::Unknown
                } else if is_network_expression(callee) || is_ai_expression(callee) {
                    for argument in arguments { self.expression(argument); }
                    Type::Unknown
                } else if is_device_expression(callee) {
                    // Device adapter signatures are runtime/platform dependent.
                    // Validate argument expressions here; the selected host adapter
                    // performs operation-specific arity and value validation.
                    for argument in arguments {
                        self.expression(argument);
                    }
                    Type::Unknown
                } else {
                    self.error(
                        "calling a value is not supported by the initial type checker",
                        *span,
                    );
                    self.expression(callee);
                    for argument in arguments {
                        self.expression(argument);
                    }
                    Type::Unknown
                }
            }
            Expr::Member { object, span, .. } => {
                self.expression(object);
                if is_device_expression(object) || is_network_expression(object) || is_ai_expression(object) || is_import_alias_expression(object, &self.import_aliases) {
                    Type::Unknown
                } else {
                    self.error("member access requires compound types, which are not in the initial type checker", *span);
                    Type::Unknown
                }
            }
            Expr::Index { object, index, span } => {
                let object_type = self.expression(object);
                let index_type = self.expression(index);
                match object_type {
                    Type::List => {
                        self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                        Type::Unknown
                    }
                    Type::ListOf(element) => {
                        self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                        *element
                    }
                    Type::Tuple => {
                        self.expect_type(index_type, Type::Int, expr_span(index), "sequence index");
                        Type::Unknown
                    }
                    Type::TupleOf(elements) => {
                        self.expect_type(index_type.clone(), Type::Int, expr_span(index), "sequence index");
                        if let Expr::Integer { value, .. } = index.as_ref() {
                            value.parse::<usize>().ok().and_then(|position| elements.get(position).cloned()).unwrap_or(Type::Unknown)
                        } else if let Some(first) = elements.first() {
                            if elements.iter().all(|element| element == first) { first.clone() } else { Type::Unknown }
                        } else { Type::Unknown }
                    }
                    Type::Dict => {
                        if !matches!(index_type, Type::Int | Type::String | Type::Unknown) {
                            self.error(format!("dictionary index must be Int or String, found {index_type}"), expr_span(index));
                        }
                        Type::Unknown
                    }
                    Type::DictOf(key, value) => {
                        self.expect_type(index_type, *key, expr_span(index), "dictionary key type mismatch");
                        *value
                    }
                    Type::String => {
                        self.expect_type(index_type, Type::Int, expr_span(index), "string index");
                        Type::String
                    }
                    Type::Unknown => Type::Unknown,
                    other => {
                        self.error(format!("cannot index a value of type {other}"), *span);
                        Type::Unknown
                    }
                }
            }
        }
    }

    fn binary_type(&mut self, lhs: Type, operator: &TokenKind, rhs: Type, span: Span) -> Type {
        if lhs == Type::Unknown || rhs == Type::Unknown {
            return Type::Unknown;
        }
        match operator {
            TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent => {
                if lhs == rhs && matches!(&lhs, Type::Int | Type::Float) {
                    lhs
                } else {
                    self.error(format!("arithmetic operator requires matching numeric types, found {lhs} and {rhs}"), span);
                    Type::Unknown
                }
            }
            TokenKind::Less
            | TokenKind::LessEqual
            | TokenKind::Greater
            | TokenKind::GreaterEqual => {
                if lhs == rhs && matches!(lhs, Type::Int | Type::Float) {
                    Type::Bool
                } else {
                    self.error(
                        format!(
                            "comparison requires matching numeric types, found {lhs} and {rhs}"
                        ),
                        span,
                    );
                    Type::Unknown
                }
            }
            TokenKind::Equal | TokenKind::NotEqual => {
                if lhs == rhs && lhs != Type::Unit {
                    Type::Bool
                } else {
                    self.error(
                        format!("equality requires matching non-Unit types, found {lhs} and {rhs}"),
                        span,
                    );
                    Type::Unknown
                }
            }
            TokenKind::Ampersand | TokenKind::Pipe | TokenKind::Caret => {
                if lhs == Type::Int && rhs == Type::Int {
                    Type::Int
                } else {
                    self.error(
                        format!("bitwise operator requires Int operands, found {lhs} and {rhs}"),
                        span,
                    );
                    Type::Unknown
                }
            }
            _ => {
                self.error(
                    "unsupported binary operator in the initial type checker",
                    span,
                );
                Type::Unknown
            }
        }
    }
}

// A non-Unit function must return on every statically guaranteed path.
// Loops are deliberately not treated as guaranteed returns: even a
// syntactically constant condition is not yet part of control-flow analysis.
fn block_guarantees_return(statements: &[Stmt]) -> bool {
    statements.iter().any(statement_guarantees_return)
}

fn statement_guarantees_return(statement: &Stmt) -> bool {
    match statement {
        Stmt::Return { .. } => true,
        Stmt::If {
            then_body,
            else_body: Some(else_body),
            ..
        } => block_guarantees_return(then_body) && block_guarantees_return(else_body),
        _ => false,
    }
}

fn is_import_alias_expression(expression: &Expr, aliases: &HashSet<String>) -> bool {
    matches!(expression, Expr::Identifier { name, .. } if aliases.contains(name))
}

fn is_import_member_expression(expression: &Expr, aliases: &HashSet<String>) -> bool {
    matches!(expression, Expr::Member { object, .. } if is_import_alias_expression(object, aliases))
}

fn is_std_stats_call(expression: &Expr) -> bool {
    let Expr::Member { object, name: function, .. } = expression else { return false; };
    let Expr::Member { object: root, name: module, .. } = object.as_ref() else { return false; };
    matches!(root.as_ref(), Expr::Identifier { name, .. } if name == "std")
        && module == "stats"
        && matches!(function.as_str(), "mean" | "median" | "variance" | "standard_deviation")
}

fn std_module_builtin_call(expression: &Expr) -> Option<&str> {
    let Expr::Member { object, name: function, .. } = expression else { return None; };
    let Expr::Member { object: root, name: module, .. } = object.as_ref() else { return None; };
    if !matches!(root.as_ref(), Expr::Identifier { name, .. } if name == "std") {
        return None;
    }
    let allowed = match module.as_str() {
        "strings" => matches!(function.as_str(), "upper" | "lower" | "trim" | "trim_start" | "trim_end" | "contains" | "starts_with" | "ends_with" | "replace" | "split" | "join"),
        "collections" => matches!(function.as_str(), "len" | "push" | "pop" | "keys" | "has_key" | "remove" | "values" | "sorted" | "reverse" | "range" | "sum"),
        "math" => matches!(function.as_str(), "abs" | "sqrt" | "floor" | "ceil" | "round" | "pow" | "min" | "max"),
        "stats" => matches!(function.as_str(), "mean" | "median" | "variance" | "standard_deviation"),
        _ => false,
    };
    allowed.then_some(function.as_str())
}

fn is_ai_expression(expression: &Expr) -> bool {
    match expression {
        Expr::Identifier { name, .. } => name == "ai",
        Expr::Member { object, .. } => is_ai_expression(object),
        _ => false,
    }
}

fn is_network_expression(expression: &Expr) -> bool {
    match expression {
        Expr::Identifier { name, .. } => name == "net" || name == "web",
        Expr::Member { object, .. } => is_network_expression(object),
        _ => false,
    }
}

fn is_device_expression(expression: &Expr) -> bool {
    match expression {
        Expr::Identifier { name, .. } => name == "device",
        Expr::Member { object, .. } => is_device_expression(object),
        _ => false,
    }
}

fn expr_span(expression: &Expr) -> Span {
    match expression {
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

#[cfg(test)]
mod tests {
    use super::check;
    use crate::lexer::tokenize;
    use crate::parser::parse;

    fn checked(source: &str) -> Result<(), Vec<super::TypeError>> {
        let tokens = tokenize(source).expect("source should tokenize");
        let program = parse(&tokens).expect("source should parse");
        crate::semantic::analyze(&program).expect("source should pass name resolution");
        check(&program)
    }

    #[test]
    fn device_namespace_calls_allow_host_validated_arguments() {
        assert!(checked("device.camera.pixel(1, 1)\n").is_ok());
        assert!(checked("device.battery.is_supported()\n").is_ok());
    }
    #[test]
    fn ai_namespace_calls_pass_static_name_and_type_analysis() {
        assert!(checked("let result = ai.text.generate(\"explain ownership\")\nprint(result)\n").is_ok());
        assert!(checked("let vector = ai.embeddings.create(\"mosh\")\nprint(vector)\n").is_ok());
    }

    #[test]
    fn network_and_web_namespace_calls_pass_static_name_and_type_analysis() {
        assert!(checked("let addresses = net.dns.resolve(\"localhost\", 80)\nprint(addresses)\n").is_ok());
        assert!(checked("let response = web.http.get(\"http://localhost/\", 1000)\nprint(response)\n").is_ok());
    }
    #[test]
    fn namespaced_standard_library_calls_are_type_checked_as_builtins() {
        assert!(checked("let title = std.strings.trim(\"  mosh  \")\nprint(std.strings.upper(title))\n").is_ok());
        assert!(checked("let numbers = std.collections.range(1, 5)\nstd.collections.push(numbers, 5)\nprint(std.collections.sum(numbers))\n").is_ok());
        assert!(checked("print(std.stats.mean([1, 2, 3]))\nprint(std.stats.standard_deviation((1, 2, 3)))\n").is_ok());
        assert!(checked("print(std.math.pow(2, 8))\nprint(std.math.sqrt(81))\n").is_ok());
        assert!(checked("std.math.sqrt(\"not a number\")\n").is_err());
    }
    #[test]
    fn accepts_device_namespace_calls_as_host_resolved_values() {
        let tokens = crate::lexer::tokenize("device.camera.is_supported()\n").unwrap();
        let program = crate::parser::parse(&tokens).unwrap();
        assert!(check(&program).is_ok());
    }

    #[test]
    fn accepts_annotated_and_inferred_values() {
        assert!(
            checked("let age: Int = 25\nlet name: String = \"Mosh\"\nlet total = age + 5\n")
                .is_ok()
        );
    }

    #[test]
    fn rejects_mismatched_initializer_and_assignment() {
        assert!(checked("let age: Int = \"twenty\"\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("initializer type mismatch")));
        assert!(
            checked("function main():\n    mut age: Int = 1\n    age = 2.5\n")
                .unwrap_err()
                .iter()
                .any(|e| e.message.contains("assignment type mismatch"))
        );
    }

    #[test]
    fn rejects_mixed_numeric_arithmetic_without_conversion() {
        assert!(checked("let result = 1 + 2.0\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("matching numeric types")));
    }

    #[test]
    fn requires_boolean_conditions() {
        assert!(checked("if 1:\n    print(1)\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("if condition must be Bool")));
        assert!(checked("while true:\n    print(1)\n").is_ok());
    }

    #[test]
    fn checks_function_arguments_and_return_types() {
        assert!(checked(
            "function add(a: Int, b: Int) -> Int:\n    return a + b\nlet answer = add(1, 2)\n"
        )
        .is_ok());
        assert!(checked("function add(a: Int, b: Int) -> Int:\n    return a + b\nlet answer = add(1, \"two\")\n").unwrap_err().iter().any(|e| e.message.contains("argument 2")));
        assert!(checked("function wrong() -> Int:\n    return \"no\"\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("return type mismatch")));
    }

    #[test]
    fn omitted_function_return_type_means_unit() {
        assert!(checked("function greet():\n    print(\"hello\")\n").is_ok());
        assert!(checked("function wrong():\n    return 1\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("return type mismatch")));
    }

    #[test]
    fn rejects_non_unit_functions_with_a_fallthrough_path() {
        let errors =
            checked("function maybe(flag: Bool) -> Int:\n    if flag:\n        return 1\n")
                .unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.message.contains("may finish without returning Int")));
    }

    #[test]
    fn accepts_non_unit_functions_when_all_if_branches_return() {
        assert!(checked(
            "function choose(flag: Bool) -> Int:\n    if flag:\n        return 1\n    else:\n        return 2\n"
        )
        .is_ok());
    }

    #[test]
    fn does_not_assume_while_loop_returns() {
        let errors =
            checked("function maybe() -> Int:\n    while true:\n        return 1\n").unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.message.contains("may finish without returning Int")));
    }

    #[test]
    fn rejects_unknown_type_names() {
        assert!(checked("let value: Decimal = 1\n")
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("unknown type 'Decimal'")));
    }

    #[test]
    fn infers_collection_kinds_and_accepts_valid_indices() {
        assert!(checked("let values: List = [1, 2, 3]\nlet mapping: Dict = {\"a\": 1}\nlet pair: Tuple = (1, \"x\")\nlet first = values[0]\nlet item = mapping[\"a\"]\nlet letter = \"mosh\"[1]\n").is_ok());
    }

    #[test]
    fn rejects_heterogeneous_list_and_dictionary_entries() {
        let list_errors = checked("let values = [1, \"two\"]\n").unwrap_err();
        assert!(list_errors.iter().any(|e| e.message.contains("list elements must have one consistent type")));
        let dict_errors = checked("let values = {\"a\": 1, \"b\": \"two\"}\n").unwrap_err();
        assert!(dict_errors.iter().any(|e| e.message.contains("dictionary values must have one consistent type")));
    }

    #[test]
    fn rejects_invalid_sequence_indices_and_non_iterable_for_loops() {
        let index_errors = checked("let values = [1, 2]\nlet item = values[\"zero\"]\n").unwrap_err();
        assert!(index_errors.iter().any(|e| e.message.contains("sequence index")));
        let loop_errors = checked("for item in 42:\n    print(item)\n").unwrap_err();
        assert!(loop_errors.iter().any(|e| e.message.contains("for loop requires")));
    }

    #[test]
    fn validates_parameterized_collection_literal_annotations() {
        assert!(checked("let values: List<Int> = [1, 2, 3]\n").is_ok());
        assert!(checked("let mapping: Dict<String, Int> = {\"a\": 1}\n").is_ok());
        assert!(checked("let pair: Tuple<Int, String> = (1, \"x\")\n").is_ok());

        let list_error = checked("let values: List<Int> = [1, \"two\"]\n").unwrap_err();
        assert!(list_error.iter().any(|e| e.message.contains("list elements must have one consistent type")));
        let dict_error = checked("let values: Dict<String, Int> = {\"a\": \"wrong\"}\n").unwrap_err();
        assert!(dict_error.iter().any(|e| e.message.contains("initializer type mismatch")));
        let tuple_error = checked("let pair: Tuple<Int, String> = (1, 2)\n").unwrap_err();
        assert!(tuple_error.iter().any(|e| e.message.contains("initializer type mismatch")));
    }

    #[test]
    fn rejects_invalid_generic_collection_arities_and_malformed_arguments() {
        assert!(checked("let values: Dict<String> = {}\n").unwrap_err().iter().any(|e| e.message.contains("expects 2 type argument")));
        assert!(checked("let values: List<Int, String> = []\n").unwrap_err().iter().any(|e| e.message.contains("expects 1 type argument")));
        assert!(checked("let values: List<Int, String> = []\n").unwrap_err().iter().any(|e| e.message.contains("expects 1 type argument")));
    }

    #[test]
    fn supports_recursively_nested_generic_collection_types() {
        assert!(checked(
            "let matrix: List<List<Int>> = [[1, 2], [3, 4]]\nlet first: Int = matrix[0][0]\nlet first_row: List<Int> = matrix[0]\nlet lookup: Dict<String, List<Int>> = {\"scores\": [8, 9]}\nlet score: Int = lookup[\"scores\"][1]\nlet records: List<Dict<String, Int>> = [{\"age\": 30}]\nlet age: Int = records[0][\"age\"]\nlet nested_tuple: Tuple<String, List<Int>> = (\"values\", [4, 5])\nlet tuple_value: Int = nested_tuple[1][0]\n"
        ).is_ok());
        assert!(checked(
            "function first_row(rows: List<List<Int>>) -> List<Int>:\n    return rows[0]\nlet result: Int = first_row([[6, 7]])[0]\n"
        ).is_ok());
        let bad_inner = checked("let matrix: List<List<Int>> = [[1], [\"bad\"]]\n").unwrap_err();
        assert!(bad_inner.iter().any(|e| e.message.contains("list elements must have one consistent type") || e.message.contains("initializer type mismatch")));
        let bad_key = checked("let values: Dict<String, List<Int>> = {\"x\": [1]}\nlet item = values[1]\n").unwrap_err();
        assert!(bad_key.iter().any(|e| e.message.contains("dictionary key type mismatch")));
    }

    #[test]
    fn propagates_generic_types_through_variables_functions_and_indexing() {
        assert!(checked(
            "let values: List<Int> = [1, 2]\nlet first: Int = values[0]\nfunction head(items: List<String>) -> String:\n    return items[0]\nlet word: String = head([\"mosh\"])\nfunction make() -> List<Int>:\n    return [3, 4]\nlet generated: Int = make()[1]\n"
        ).is_ok());
        assert!(checked(
            "let mapping: Dict<String, Int> = {\"answer\": 42}\nlet answer: Int = mapping[\"answer\"]\nlet pair: Tuple<Int, String> = (7, \"seven\")\nlet word: String = pair[1]\n"
        ).is_ok());
        let wrong_index = checked("let values: List<Int> = [1]\nlet text: String = values[0]\n").unwrap_err();
        assert!(wrong_index.iter().any(|e| e.message.contains("initializer type mismatch")));
        let wrong_argument = checked("function head(items: List<Int>) -> Int:\n    return items[0]\nlet result = head([\"wrong\"])\n").unwrap_err();
        assert!(wrong_argument.iter().any(|e| e.message.contains("argument 1")));
        let wrong_return = checked("function make() -> List<Int>:\n    return [\"wrong\"]\n").unwrap_err();
        assert!(wrong_return.iter().any(|e| e.message.contains("return type mismatch")));
    }

    #[test]
    fn validates_parameterized_collection_index_assignments() {
        assert!(checked("mut values: List<Int> = [1]\nvalues[0] = 2\n").is_ok());
        let list_error = checked("mut values: List<Int> = [1]\nvalues[0] = \"bad\"\n").unwrap_err();
        assert!(list_error.iter().any(|e| e.message.contains("list element assignment type mismatch")));
        let dict_error = checked("mut values: Dict<String, Int> = {\"a\": 1}\nvalues[\"a\"] = \"bad\"\n").unwrap_err();
        assert!(dict_error.iter().any(|e| e.message.contains("dictionary value assignment type mismatch")));
    }

    #[test]
    fn propagates_generic_types_through_collection_builtins_and_loops() {
        assert!(checked(
            "mut values: List<Int> = [1]\npush(values, 2)\nlet last: Int = pop(values)\nfor item in values:\n    let checked_item: Int = item\nlet mapping: Dict<String, Int> = {\"a\": 1}\nlet all_keys: List<String> = keys(mapping)\nlet removed: Int = remove(mapping, \"a\")\n"
        ).is_ok());
        let bad_push = checked("mut values: List<Int> = [1]\npush(values, \"bad\")\n").unwrap_err();
        assert!(bad_push.iter().any(|e| e.message.contains("push() value type mismatch")));
    }

    #[test]
    fn propagates_nested_types_through_mutations_and_function_returns() {
        assert!(checked(
            "function build() -> List<Dict<String, List<Int>>>:\n    return [{\"scores\": [4, 5]}]\nmut records: List<Dict<String, List<Int>>> = build()\npush(records[0][\"scores\"], 6)\nrecords[0][\"scores\"][0] = 7\nlet result: Int = records[0][\"scores\"][2]\n"
        ).is_ok());

        let bad_push = checked(
            "mut matrix: List<List<Int>> = [[1]]\npush(matrix[0], \"bad\")\n"
        ).unwrap_err();
        assert!(bad_push.iter().any(|error| error.message.contains("push() value type mismatch")));

        let bad_nested_assignment = checked(
            "mut matrix: List<List<Int>> = [[1]]\nmatrix[0][0] = \"bad\"\n"
        ).unwrap_err();
        assert!(bad_nested_assignment.iter().any(|error| error.message.contains("list element assignment type mismatch")));
    }

    #[test]
    fn infers_empty_dictionary_key_and_value_types_from_first_assignment() {
        assert!(checked(
            "mut scores = {}\nscores[\"alice\"] = 10\nscores[\"bob\"] = 20\nlet first: Int = scores[\"alice\"]\n"
        ).is_ok());

        let bad_value = checked(
            "mut scores = {}\nscores[\"alice\"] = 10\nscores[\"bob\"] = \"wrong\"\n"
        ).unwrap_err();
        assert!(bad_value.iter().any(|error| error.message.contains("dictionary value assignment type mismatch")));

        let bad_key = checked(
            "mut scores = {}\nscores[\"alice\"] = 10\nscores[1] = 20\n"
        ).unwrap_err();
        assert!(bad_key.iter().any(|error| error.message.contains("dictionary key type mismatch")));

        assert!(checked(
            "mut scores: Dict<String, Int> = {}\nscores[\"alice\"] = 10\n"
        ).is_ok());
    }

    #[test]
    fn infers_empty_list_element_type_from_first_push() {
        assert!(checked(
            "let items = []\npush(items, 7)\nlet first: Int = items[0]\npush(items, 8)\n"
        ).is_ok());

        let mismatch = checked(
            "let items = []\npush(items, 7)\npush(items, \"wrong\")\n"
        ).unwrap_err();
        assert!(mismatch.iter().any(|error| error.message.contains("push() value type mismatch")));

        let annotated = checked(
            "let items: List<Int> = []\npush(items, 7)\nlet first: Int = pop(items)\n"
        );
        assert!(annotated.is_ok());
    }

    #[test]
    fn infers_generic_dictionary_and_sequence_builtin_results() {
        assert!(checked(
            r#"let mapping: Dict<String, List<Int>> = {"scores": [3, 4]}
let all_keys: List<String> = keys(mapping)
let all_values: List<List<Int>> = values(mapping)
let present: Bool = has_key(mapping, "scores")
let removed: List<Int> = remove(mapping, "scores")
let reversed: List<List<Int>> = reverse(all_values)
let ordered: List<Int> = sorted([3, 1, 2])
let parts: List<String> = split("a,b", ",")
let joined: String = join(parts, ";")
"#
        ).is_ok());

        let bad_key = checked(
            r#"let mapping: Dict<String, Int> = {"a": 1}
let result = remove(mapping, 1)
"#
        ).unwrap_err();
        assert!(bad_key.iter().any(|error| error.message.contains("remove() key type mismatch")));

        let bad_join = checked(
            r#"let result = join([1, 2], ",")
"#
        ).unwrap_err();
        assert!(bad_join.iter().any(|error| error.message.contains("join() list type mismatch")));
    }

    #[test]
    fn accepts_for_loops_over_supported_collection_kinds() {
        assert!(checked("for item in [1, 2, 3]:\n    print(item)\nfor key in {\"a\": 1}:\n    print(key)\nfor ch in \"mosh\":\n    print(ch)\n").is_ok());
    }

    #[test]
    fn validates_len_argument_kinds() {
        assert!(checked(
            "len(\"mosh\")\nlen([1, 2])\nlen({\"a\": 1})\nlen((1, 2))\n"
        ).is_ok());

        let errors = checked("len(42)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains(
            "len() expects a List, Dict, Tuple, or String"
        )));
    }

    #[test]
    fn allows_print_as_the_provisional_polymorphic_builtin() {
        assert!(checked("print(1, \"hello\", true)\n").is_ok());
    }
    #[test]
    fn imported_module_members_are_deferred_to_runtime() {
        assert!(checked(r#"import "./math.mosh" as math
function main():
    let answer = math.add(2, 3)
"#).is_ok());
    }

    #[test]
    fn imported_module_values_can_be_passed_to_functions() {
        assert!(checked(r#"import "./data.mosh" as data
function consume(value: Int):
    print(value)
function main():
    consume(data.answer)
"#).is_ok());
    }

    #[test]
    fn source_ownership_rejects_use_after_move() {
        let errors = checked("let first = \"owned\"\nlet second = first\nprint(first)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'first'")));
    }

    #[test]
    fn source_ownership_moves_into_user_functions_but_print_borrows() {
        assert!(checked("let message = \"hello\"\nprint(message)\nprint(message)\n").is_ok());
        let errors = checked("function consume(value: String):\n    print(value)\nlet message = \"hello\"\nconsume(message)\nprint(message)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'message'")));
    }

    #[test]
    fn explicit_shared_borrow_is_scoped_to_the_call() {
        assert!(checked("function inspect(value: String):\n    print(value)\nlet message = \"hello\"\ninspect(&message)\nprint(message)\n").is_ok());
        let errors = checked("function combine(left: String, right: String):\n    print(left)\n    print(right)\nlet message = \"hello\"\ncombine(&message, message)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("cannot move 'message' while it is borrowed")));
    }

    #[test]
    fn reference_parameter_contracts_require_explicit_matching_borrows() {
        assert!(checked(
            "function inspect(value: &String):\n    print(value)\nlet message = \"hello\"\ninspect(&message)\n"
        ).is_ok());
        let missing_borrow = checked(
            "function inspect(value: &String):\n    print(value)\nlet message = \"hello\"\ninspect(message)\n"
        ).unwrap_err();
        assert!(missing_borrow.iter().any(|error| error.message.contains("argument 1 to 'inspect': expected &String, found String")));

        assert!(checked(
            "function update(value: &mut String):\n    value = \"updated\"\nmut message = \"hello\"\nupdate(&mut message)\n"
        ).is_ok());
        let shared_for_exclusive = checked(
            "function update(value: &mut String):\n    value = \"updated\"\nmut message = \"hello\"\nupdate(&message)\n"
        ).unwrap_err();
        assert!(shared_for_exclusive.iter().any(|error| error.message.contains("expected &mut String, found &String")));
    }

    #[test]
    fn mutable_reference_arguments_can_safely_reborrow_as_shared() {
        assert!(checked(
            "function inspect(value: &String):\n    print(value)\nfunction relay(value: &mut String):\n    inspect(&value)\nmut message = \"hello\"\nrelay(&mut message)\n"
        ).is_ok());
    }

    #[test]
    fn mutable_reference_parameters_can_be_forwarded_exclusively() {
        assert!(checked(
            "function increment(value: &mut Int):\n    value = value + 1\nfunction relay(value: &mut Int):\n    increment(&mut value)\nmut count = 1\nrelay(&mut count)\n"
        ).is_ok());
    }

    #[test]
    fn mutable_reference_return_is_tied_to_mutable_input() {
        assert!(checked(
            "function forward(value: &mut String) -> &mut String:\n    return value\nfunction update(value: &mut String):\n    value = \"updated\"\nmut message = \"before\"\nupdate(forward(&mut message))\n"
        ).is_ok());
        let errors = checked(
            "function invalid(value: &String) -> &mut String:\n    return &mut value\n"
        ).unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn references_cannot_be_stored_in_variables_or_nested_aggregates() {
        let local = checked("let message = \"hello\"\nlet alias: &String\n");
        assert!(local.unwrap_err().iter().any(|error| error.message.contains("references may only be declared as function parameter types")));
        let nested = checked("function consume(values: List<&String>):\n    print(values)\n");
        assert!(nested.unwrap_err().iter().any(|error| error.message.contains("references cannot be nested inside aggregate types")));
        assert!(checked("function inspect(value: &List<String>):\n    print(value)\nlet values = [\"a\"]\ninspect(&values)\n").is_ok());
    }

    #[test]
    fn reference_returns_are_allowed_only_from_reference_parameters() {
        assert!(checked(
            "function forward(value: &String) -> &String:\n    return value\nfunction consume(value: &String):\n    print(value)\nlet message = \"stable\"\nconsume(forward(&message))\n"
        ).is_ok());
        let errors = checked(
            "function escape(value: &String) -> &String:\n    let local = \"temporary\"\n    return &local\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("returned reference would outlive its local owner")));
    }

    #[test]
    fn named_lifetimes_bind_reference_returns_to_matching_inputs() {
        assert!(checked(
            "function forward(value: &'a String) -> &'a String:\n    return value\nfunction consume(value: &'a String):\n    print(value)\nlet message = \"stable\"\nconsume(forward(&message))\n"
        ).is_ok());

        let mismatched = checked(
            "function invalid(first: &'a String, second: &'b String) -> &'a String:\n    return second\n"
        ).unwrap_err();
        assert!(mismatched.iter().any(|error| error.message.contains("does not satisfy lifetime 'a")));

        let unbound = checked(
            "function invalid(value: &'a String) -> &'b String:\n    return value\n"
        ).unwrap_err();
        assert!(unbound.iter().any(|error| error.message.contains("return lifetime 'b is not declared")));
    }

    #[test]
    fn generic_collection_parameters_are_owned_values() {
        let errors = checked("function consume(items: List<String>):\n    print(items)\nlet words: List<String> = [\"one\", \"two\"]\nconsume(words)\nprint(words)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'words'")));
    }


    #[test]
    fn mutable_borrows_require_mutable_bindings_and_are_call_scoped() {
        assert!(checked("function inspect(value: String):\n    print(value)\nmut message = \"hello\"\ninspect(&mut message)\nprint(message)\n").is_ok());
        let immutable = checked("function inspect(value: String):\n    print(value)\nlet message = \"hello\"\ninspect(&mut message)\n").unwrap_err();
        assert!(immutable.iter().any(|error| error.message.contains("cannot mutably borrow immutable binding 'message'")));
    }

    #[test]
    fn mutable_borrows_conflict_with_shared_and_other_mutable_borrows() {
        let shared_conflict = checked("function combine(a: String, b: String):\n    print(a)\n    print(b)\nmut message = \"hello\"\ncombine(&mut message, &message)\n").unwrap_err();
        assert!(shared_conflict.iter().any(|error| error.message.contains("conflicting borrow of 'message'")));

        let exclusive_conflict = checked("function combine(a: String, b: String):\n    print(a)\n    print(b)\nmut message = \"hello\"\ncombine(&mut message, &mut message)\n").unwrap_err();
        assert!(exclusive_conflict.iter().any(|error| error.message.contains("conflicting borrow of 'message'")));
    }

    #[test]
    fn shared_borrows_can_coexist_and_release_after_the_call() {
        assert!(checked("function inspect(a: String, b: String):\n    print(a)\n    print(b)\nlet message = \"hello\"\ninspect(&message, &message)\nprint(message)\n").is_ok());
    }

    #[test]
    fn function_parameters_can_be_rebound_locally_or_through_mutable_borrows() {
        assert!(checked("function increment(value: Int):\n    value = value + 1\nmut count = 4\nincrement(&mut count)\n").is_ok());
    }


    #[test]
    fn type_checks_registered_native_c_calls_and_rejects_bad_arguments() {
        use super::check_with_c_functions;
        use crate::c_abi::CFunctionDeclaration;
        let tokens = tokenize("native_abs(12)\\nnative_pow(2.0, 5.0)\\n").unwrap();
        let program = parse(&tokens).unwrap();
        let bindings = vec![
            ("native_abs".to_string(), CFunctionDeclaration::new("C", "libc.so.6", "abs", &["CInt"], "CInt").unwrap()),
            ("native_pow".to_string(), CFunctionDeclaration::new("C", "libm.so.6", "pow", &["CDouble", "CDouble"], "CDouble").unwrap()),
        ];
        assert!(check_with_c_functions(&program, &bindings).is_ok());

        let wrong = parse(&tokenize("native_abs(1.5)\\n").unwrap()).unwrap();
        assert!(check_with_c_functions(&wrong, &bindings).unwrap_err().iter()
            .any(|error| error.message.contains("expected Int")));
    }

    #[test]
    fn type_checker_rejects_unsupported_native_c_signatures_and_duplicate_names() {
        use super::check_with_c_functions;
        use crate::c_abi::CFunctionDeclaration;
        let program = parse(&tokenize("native_ptr(1)\\n").unwrap()).unwrap();
        let pointer = CFunctionDeclaration::new("C", "libc.so.6", "puts", &["CPtr"], "CInt").unwrap();
        assert!(check_with_c_functions(&program, &[("native_ptr".into(), pointer)]).unwrap_err()
            .iter().any(|error| error.message.contains("not supported by the Mosh type checker")));

        let integer = CFunctionDeclaration::new("C", "libc.so.6", "abs", &["CInt"], "CInt").unwrap();
        let duplicates = vec![("native_abs".into(), integer.clone()), ("native_abs".into(), integer)];
        assert!(check_with_c_functions(&program, &duplicates).unwrap_err()
            .iter().any(|error| error.message.contains("duplicate function type declaration")));
    }

}
