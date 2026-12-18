//! Source-level ownership analysis for Mosh programs.
//!
//! Non-Copy values (String and collection values) move when transferred into
//! bindings, user-function parameters, or return values. Built-ins borrow their
//! arguments for the duration of the call. Reference parameters preserve the
//! caller's owner origin; returned references are allowed only when every normal
//! return path resolves to the same live input-reference origin. References
//! cannot be stored in local bindings or aggregates.
use std::collections::{HashMap, HashSet};

use crate::lexer::Span;
use crate::ownership::{BorrowKind, OwnershipState, Place};
use crate::parser::{Expr, Program, Stmt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceOwnershipError {
    pub message: String,
    pub span: Span,
}

/// A reference's provenance is the original owner, not the local parameter
/// name used to forward it. Parameter origins are symbolic links to caller-owned
/// values and therefore remain valid only while that parameter binding is active.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ReferenceOrigin {
    Local { binding_id: u64, scope_depth: usize, owner_name: String },
    Parameter { binding_id: u64, function: String, parameter: String, owner_name: String },
}

#[derive(Clone, PartialEq, Eq)]
enum ValueKind {
    Copy,
    Owned,
    List(Box<ValueKind>),
    Dict(Box<ValueKind>),
    Tuple(Vec<ValueKind>),
    Unknown,
    UnknownOwned,
}

impl ValueKind {
    fn owns_data(&self) -> bool {
        match self {
            Self::Copy | Self::Unknown => false,
            Self::Owned | Self::UnknownOwned => true,
            Self::List(_) | Self::Dict(_) | Self::Tuple(_) => true,
        }
    }

    fn from_type_name(name: &str) -> Self {
        let name = name.trim();
        if name == "String" { return Self::Owned; }
        if name == "List" { return Self::List(Box::new(Self::UnknownOwned)); }
        if name == "Dict" { return Self::Dict(Box::new(Self::UnknownOwned)); }
        if name == "Tuple" { return Self::Tuple(vec![Self::UnknownOwned]); }
        if let Some(inner) = generic_arguments(name, "List") {
            return Self::List(Box::new(Self::from_type_name(inner.first().map(String::as_str).unwrap_or(""))));
        }
        if let Some(inner) = generic_arguments(name, "Dict") {
            return Self::Dict(Box::new(Self::from_type_name(inner.get(1).map(String::as_str).unwrap_or(""))));
        }
        if let Some(inner) = generic_arguments(name, "Tuple") {
            return Self::Tuple(inner.iter().map(|part| Self::from_type_name(part)).collect());
        }
        if matches!(name, "Int" | "Float" | "Bool" | "Unit") { Self::Copy } else { Self::Unknown }
    }

    fn indexed(&self, index: &Expr) -> Self {
        match self {
            Self::List(element) | Self::Dict(element) => (**element).clone(),
            Self::Tuple(elements) => {
                if let Expr::Integer { value, .. } = index {
                    value.parse::<usize>().ok().and_then(|i| elements.get(i)).cloned().unwrap_or(Self::Unknown)
                } else { Self::Unknown }
            }
            Self::Owned => Self::Copy,
            Self::Copy => Self::Copy,
            Self::Unknown => Self::Unknown,
            Self::UnknownOwned => Self::UnknownOwned,
        }
    }
}

/// Join possible element types without assuming that a heterogeneous collection is Copy.
/// A projection from a collection may select any element, so mixed or unresolved
/// element kinds must conservatively behave as owned.
fn join_value_kinds(left: ValueKind, right: ValueKind) -> ValueKind {
    use ValueKind::*;
    match (left, right) {
        (Copy, Copy) => Copy,
        (Owned, Owned) => Owned,
        (Unknown, Unknown) => UnknownOwned,
        (UnknownOwned, _) | (_, UnknownOwned) => UnknownOwned,
        (List(a), List(b)) => List(Box::new(join_value_kinds(*a, *b))),
        (Dict(a), Dict(b)) => Dict(Box::new(join_value_kinds(*a, *b))),
        (Tuple(a), Tuple(b)) if a.len() == b.len() => Tuple(
            a.into_iter().zip(b).map(|(left, right)| join_value_kinds(left, right)).collect()
        ),
        (a, b) if a == b => a,
        _ => UnknownOwned,
    }
}

fn generic_arguments<'a>(name: &'a str, outer: &str) -> Option<Vec<String>> {
    let rest = name.strip_prefix(outer)?.strip_prefix('<')?;
    let inner = rest.strip_suffix('>')?;
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut parts = Vec::new();
    for (index, ch) in inner.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(inner[start..index].trim().to_owned());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    if !inner.trim().is_empty() { parts.push(inner[start..].trim().to_owned()); }
    Some(parts)
}

#[derive(Default)]
struct Analyzer {
    state: OwnershipState,
    scopes: Vec<HashMap<String, ValueKind>>,
    mutable_scopes: Vec<HashSet<String>>,
    binding_ids: Vec<HashMap<String, u64>>,
    next_binding_id: u64,
    errors: Vec<SourceOwnershipError>,
    function_returns: HashMap<String, ValueKind>,
    reference_origins: HashMap<u64, ReferenceOrigin>,
    current_functions: Vec<String>,
    reference_returns: Vec<bool>,
    function_reference_returns: HashMap<String, HashSet<usize>>,
    function_parameter_mutability: HashMap<String, Vec<bool>>,
    ambiguous_reference_returns: HashSet<String>,
    incomplete_reference_returns: HashSet<String>,
}

pub fn check_program(program: &Program) -> Result<(), Vec<SourceOwnershipError>> {
    let mut analyzer = Analyzer::default();
    analyzer.scopes.push(HashMap::new());
    analyzer.mutable_scopes.push(HashSet::new());
    analyzer.binding_ids.push(HashMap::new());
    for statement in &program.statements {
        if let Stmt::Function { name, params, return_type: Some(ty), body, .. } = statement {
            analyzer.function_returns.insert(name.clone(), ValueKind::from_type_name(&ty.name));
            if ty.name.starts_with('&') {
                if !block_always_returns(body) {
                    analyzer.incomplete_reference_returns.insert(name.clone());
                }
                let mut returned = Vec::new();
                collect_return_expressions(body, &mut returned);
                let expected_lifetime = crate::parser::reference_type_parts(&ty.name).and_then(|(lifetime, _, _)| lifetime);
                let origins = returned.iter().map(|expr|
                    parameter_origin_indices(expr, params, expected_lifetime, &analyzer.function_reference_returns)
                ).collect::<Vec<_>>();
                let complete = !origins.is_empty() && origins.iter().all(|origin| !origin.is_empty());
                let distinct = origins.into_iter().flatten().collect::<HashSet<_>>();
                let permits_multiple = expected_lifetime.is_some();
                if complete && (permits_multiple || distinct.len() == 1) {
                    analyzer.function_reference_returns.insert(name.clone(), distinct);
                } else if !returned.is_empty() {
                    analyzer.ambiguous_reference_returns.insert(name.clone());
                }
            }
        }
    }
    for statement in &program.statements {
        if let Stmt::Function { name, params, .. } = statement {
            analyzer.function_parameter_mutability.insert(
                name.clone(),
                params.iter().map(|parameter| crate::parser::reference_type_parts(&parameter.ty.name).is_some_and(|(_, mutable, _)| mutable)).collect(),
            );
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for statement in &program.statements {
            let Stmt::Function { name, params, return_type: Some(ty), body, .. } = statement else { continue; };
            if !ty.name.starts_with('&') { continue; }
            let mut returned = Vec::new();
            collect_return_expressions(body, &mut returned);
            let expected_lifetime = crate::parser::reference_type_parts(&ty.name).and_then(|(lifetime, _, _)| lifetime);
            let origins = returned.iter().map(|expr|
                parameter_origin_indices(expr, params, expected_lifetime, &analyzer.function_reference_returns)
            ).collect::<Vec<_>>();
            let complete = !origins.is_empty() && origins.iter().all(|origin| !origin.is_empty());
            let distinct = origins.into_iter().flatten().collect::<HashSet<_>>();
            if complete && (expected_lifetime.is_some() || distinct.len() == 1) {
                let changed_value = analyzer.function_reference_returns.get(name) != Some(&distinct);
                analyzer.function_reference_returns.insert(name.clone(), distinct);
                analyzer.ambiguous_reference_returns.remove(name);
                if changed_value { changed = true; }
            } else if !returned.is_empty() {
                analyzer.ambiguous_reference_returns.insert(name.clone());
            }
        }
    }

    for statement in &program.statements {
        analyzer.statement(statement);
    }
    if analyzer.errors.is_empty() { Ok(()) } else { Err(analyzer.errors) }
}

fn collect_return_expressions<'a>(body: &'a [Stmt], output: &mut Vec<&'a Expr>) {
    for statement in body {
        match statement {
            Stmt::Return { value: Some(value), .. } => output.push(value),
            Stmt::If { then_body, else_body, .. } => {
                collect_return_expressions(then_body, output);
                if let Some(else_body) = else_body { collect_return_expressions(else_body, output); }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } => collect_return_expressions(body, output),
            Stmt::Try { body, catch_body, .. } => {
                collect_return_expressions(body, output);
                collect_return_expressions(catch_body, output);
            }
            _ => {}
        }
    }
}

fn block_always_returns(body: &[Stmt]) -> bool {
    for statement in body {
        let definitely_returns = match statement {
            Stmt::Return { .. } => true,
            Stmt::If { then_body, else_body: Some(else_body), .. } =>
                block_always_returns(then_body) && block_always_returns(else_body),
            Stmt::Try { body, catch_body, .. } =>
                block_always_returns(body) && block_always_returns(catch_body),
            _ => false,
        };
        if definitely_returns { return true; }
    }
    false
}

fn parameter_origin_indices(
    expression: &Expr,
    parameters: &[crate::parser::Parameter],
    expected_lifetime: Option<&str>,
    known_returns: &HashMap<String, HashSet<usize>>,
) -> HashSet<usize> {
    match expression {
        Expr::Identifier { name, .. } => parameters.iter().enumerate().filter_map(|(index, parameter)| {
            if parameter.name != *name { return None; }
            let (lifetime, _, _) = crate::parser::reference_type_parts(&parameter.ty.name)?;
            (expected_lifetime.is_none() || lifetime == expected_lifetime).then_some(index)
        }).collect(),
        Expr::Unary { operand, .. } => parameter_origin_indices(operand, parameters, expected_lifetime, known_returns),
        Expr::Call { callee, arguments, .. } => {
            let Expr::Identifier { name, .. } = callee.as_ref() else { return HashSet::new(); };
            let Some(indices) = known_returns.get(name) else { return HashSet::new(); };
            let mut origins = HashSet::new();
            for index in indices {
                if let Some(argument) = arguments.get(*index) {
                    origins.extend(parameter_origin_indices(argument, parameters, expected_lifetime, known_returns));
                }
            }
            origins
        }
        _ => HashSet::new(),
    }
}

fn is_ai_call(expression: &Expr) -> bool {
    let Expr::Member { object, .. } = expression else { return false; };
    let Expr::Member { object: root, .. } = object.as_ref() else { return false; };
    matches!(root.as_ref(), Expr::Identifier { name, .. } if name == "ai")
}

fn is_network_call(expression: &Expr) -> bool {
    let Expr::Member { object, .. } = expression else { return false; };
    let Expr::Member { object: root, .. } = object.as_ref() else { return false; };
    matches!(root.as_ref(), Expr::Identifier { name, .. } if name == "net" || name == "web")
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

impl Analyzer {
    fn close_scope(&mut self, span: Span) {
        let roots = self.binding_ids.last().map(|bindings| {
            bindings.iter().map(|(name, id)| format!("{name}#{id}")).collect::<Vec<_>>()
        }).unwrap_or_default();
        if let Err(error) = self.state.end_scope(&roots) {
            self.error(error.to_string(), span);
        }
        self.scopes.pop();
        self.mutable_scopes.pop();
        self.binding_ids.pop();
    }

    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.errors.push(SourceOwnershipError { message: message.into(), span });
    }

    fn kind_of(&self, expr: &Expr) -> ValueKind {
        match expr {
            Expr::String { .. } => ValueKind::Owned,
            Expr::Integer { .. } | Expr::Float { .. } | Expr::Boolean { .. } => ValueKind::Copy,
            Expr::Member { .. } => ValueKind::UnknownOwned,
            Expr::List { elements, .. } => ValueKind::List(Box::new(
                elements.iter().map(|element| self.kind_of(element)).reduce(join_value_kinds).unwrap_or(ValueKind::Unknown)
            )),
            Expr::Dict { entries, .. } => ValueKind::Dict(Box::new(
                entries.iter().map(|(_, value)| self.kind_of(value)).reduce(join_value_kinds).unwrap_or(ValueKind::Unknown)
            )),
            Expr::Tuple { elements, .. } => ValueKind::Tuple(elements.iter().map(|element| self.kind_of(element)).collect()),
            Expr::Identifier { name, .. } => self.scopes.iter().rev().find_map(|scope| scope.get(name).cloned()).unwrap_or(ValueKind::Unknown),
            Expr::Unary { operand, .. } => self.kind_of(operand),
            Expr::Index { object, index, .. } => self.kind_of(object).indexed(index),
            Expr::Call { callee, arguments, span } => {
                if let Expr::Identifier { name, .. } = callee.as_ref() {
                    match name.as_str() {
                        "pop" => arguments.first().map(|arg| self.kind_of(arg).indexed(&Expr::Integer { value: "0".into(), span: expr_span(arg) })).unwrap_or(ValueKind::Unknown),
                        "remove" => arguments.first().map(|arg| self.kind_of(arg).indexed(&Expr::String { value: String::new(), span: expr_span(arg) })).unwrap_or(ValueKind::Unknown),
                        "keys" => ValueKind::List(Box::new(ValueKind::Owned)),
                        "values" => match arguments.first().map(|arg| self.kind_of(arg)) {
                            Some(ValueKind::Dict(value)) => ValueKind::List(value),
                            _ => ValueKind::List(Box::new(ValueKind::UnknownOwned)),
                        },
                        "range" => ValueKind::List(Box::new(ValueKind::Copy)),
                        "sorted" => arguments.first().map(|arg| match self.kind_of(arg) {
                            ValueKind::List(element) => ValueKind::List(element),
                            ValueKind::Tuple(elements) => ValueKind::List(Box::new(elements.first().cloned().unwrap_or(ValueKind::Copy))),
                            _ => ValueKind::List(Box::new(ValueKind::UnknownOwned)),
                        }).unwrap_or(ValueKind::List(Box::new(ValueKind::UnknownOwned))),
                        "reverse" => arguments.first().map(|arg| match self.kind_of(arg) {
                            ValueKind::List(element) => ValueKind::List(element),
                            ValueKind::Tuple(elements) => ValueKind::List(Box::new(elements.first().cloned().unwrap_or(ValueKind::Copy))),
                            ValueKind::Owned => ValueKind::Owned,
                            _ => ValueKind::List(Box::new(ValueKind::UnknownOwned)),
                        }).unwrap_or(ValueKind::List(Box::new(ValueKind::UnknownOwned))),
                        _ => self.function_returns.get(name).cloned().unwrap_or(ValueKind::UnknownOwned),
                    }
                } else { ValueKind::UnknownOwned }
            }
            _ => ValueKind::UnknownOwned,
        }
    }

    fn bind(&mut self, name: &str, kind: ValueKind, mutable: bool) -> u64 {
        let id = self.next_binding_id;
        self.next_binding_id = self.next_binding_id.checked_add(1).expect("binding identifier space exhausted");
        self.scopes.last_mut().expect("scope exists").insert(name.to_owned(), kind);
        self.binding_ids.last_mut().expect("binding-id scope exists").insert(name.to_owned(), id);
        if mutable { self.mutable_scopes.last_mut().expect("mutable scope exists").insert(name.to_owned()); }
        id
    }

    fn reference_origins_of_expr(&self, expr: &Expr) -> HashSet<ReferenceOrigin> {
        match expr {
            Expr::Identifier { .. } => self.place(expr).and_then(|place| self.reference_origin(&place)).into_iter().collect(),
            Expr::Unary { operand, .. } => self.place(operand).and_then(|place| self.reference_origin(&place)).into_iter().collect(),
            Expr::Call { callee, arguments, .. } => {
                let Expr::Identifier { name, .. } = callee.as_ref() else { return HashSet::new(); };
                let Some(indices) = self.function_reference_returns.get(name) else { return HashSet::new(); };
                let mut origins = HashSet::new();
                for index in indices {
                    if let Some(argument) = arguments.get(*index) {
                        origins.extend(self.reference_origins_of_expr(argument));
                    }
                }
                origins
            }
            _ => HashSet::new(),
        }
    }

    fn reference_origin(&self, place: &Place) -> Option<ReferenceOrigin> {
        let (name, raw_id) = place.root.rsplit_once('#')?;
        let binding_id = raw_id.parse::<u64>().ok()?;
        if binding_id == u64::MAX { return None; }
        if let Some(origin) = self.reference_origins.get(&binding_id) {
            return Some(origin.clone());
        }
        let scope_depth = self.binding_ids.iter().position(|scope| scope.get(name) == Some(&binding_id))?;
        Some(ReferenceOrigin::Local { binding_id, scope_depth, owner_name: name.to_owned() })
    }

    fn place_for_origin(origin: &ReferenceOrigin) -> Place {
        match origin {
            ReferenceOrigin::Local { binding_id, owner_name, .. }
            | ReferenceOrigin::Parameter { binding_id, owner_name, .. } =>
                Place::new(format!("{owner_name}#{binding_id}")),
        }
    }

    fn origin_is_live(&self, origin: &ReferenceOrigin) -> bool {
        let binding_id = match origin {
            ReferenceOrigin::Local { binding_id, .. }
            | ReferenceOrigin::Parameter { binding_id, .. } => binding_id,
        };
        self.binding_ids.iter().any(|scope| scope.values().any(|id| id == binding_id))
    }

    fn origin_description(origin: &ReferenceOrigin) -> String {
        match origin {
            ReferenceOrigin::Local { binding_id, scope_depth, .. } =>
                format!("local owner (binding #{binding_id}, scope {scope_depth})"),
            ReferenceOrigin::Parameter { function, parameter, .. } =>
                format!("input reference '{parameter}' of function '{function}'"),
        }
    }

    fn is_mutable_place(&self, place: &Place) -> bool {
        let Some((name, id_text)) = place.root.rsplit_once('#') else { return false; };
        let Ok(id) = id_text.parse::<u64>() else { return false; };
        self.binding_ids.iter().zip(&self.mutable_scopes).rev()
            .find(|(bindings, _)| bindings.get(name) == Some(&id))
            .is_some_and(|(_, mutable)| mutable.contains(name))
    }

    fn place(&self, expr: &Expr) -> Option<Place> {
        match expr {
            Expr::Identifier { name, .. } => {
                let id = self.binding_ids.iter().rev().find_map(|scope| scope.get(name)).copied().unwrap_or(u64::MAX);
                Some(Place::new(format!("{name}#{id}")))
            },
            Expr::Member { object, name, .. } => self.place(object).map(|p| p.field(name.clone())),
            Expr::Index { object, index, .. } => self.place(object).map(|p| {
                if let Expr::Integer { value, .. } = index.as_ref() {
                    value.parse::<usize>().map(|i| p.clone().index(i)).unwrap_or_else(|_| p.dynamic_index())
                } else { p.dynamic_index() }
            }),
            _ => None,
        }
    }

    fn transfer(&mut self, expr: &Expr) {
        if let Some(place) = self.place(expr) {
            if let Err(error) = self.state.read(&place) {
                self.error(error.to_string().replace(&place.root, place.root.split('#').next().unwrap_or(&place.root)), expr_span(expr));
                return;
            }
            if self.kind_of(expr).owns_data() {
                if let Err(error) = self.state.move_out(place.clone()) {
                    self.error(error.to_string().replace(&place.root, place.root.split('#').next().unwrap_or(&place.root)), expr_span(expr));
                }
            }
        } else {
            match expr {
                Expr::List { elements, .. } | Expr::Tuple { elements, .. } => { for element in elements { self.transfer(element); } },
                Expr::Dict { entries, .. } => for (key, value) in entries { self.transfer(key); self.transfer(value); },
                _ => self.read_expression(expr),
            }
        }
    }

    fn read_expression(&mut self, expr: &Expr) {
        if let Some(place) = self.place(expr) {
            if let Err(error) = self.state.read(&place) {
                self.error(error.to_string().replace(&place.root, place.root.split('#').next().unwrap_or(&place.root)), expr_span(expr));
            }
            return;
        }
        match expr {
            Expr::Unary { operator, operand, span } => {
                if matches!(operator, crate::lexer::TokenKind::Ampersand | crate::lexer::TokenKind::Mut) {
                    self.error("borrow must be passed directly to a function call", *span);
                }
                self.read_expression(operand);
            },
            Expr::Binary { left, right, .. } => { self.read_expression(left); self.read_expression(right); }
            Expr::Call { callee, arguments, span, .. } => {
                self.read_expression(callee);
                let builtin = matches!(callee.as_ref(), Expr::Identifier { name, .. } if crate::builtins::is_builtin(name))
                    || std_module_builtin_call(callee).is_some()
                    || is_network_call(callee)
                    || is_ai_call(callee);
                let mut active_borrows = Vec::new();
                let mut active_origins: Vec<(ReferenceOrigin, Span)> = Vec::new();
                let mutating_collection_builtin = matches!(
                    callee.as_ref(),
                    Expr::Identifier { name, .. } if matches!(name.as_str(), "push" | "pop" | "remove")
                ) || matches!(std_module_builtin_call(callee), Some("push" | "pop" | "remove"));
                for (argument_index, argument) in arguments.iter().enumerate() {
                    if builtin {
                        if mutating_collection_builtin && argument_index == 0 {
                            self.read_expression(argument);
                            if let Some(place) = self.place(argument) {
                                // Collection mutability is separate from binding rebinding:
                                // Mosh permits mutating a collection held by an immutable binding.
                                // Still model the operation as an exclusive access to catch
                                // overlapping borrows and moved projections.
                                match self.state.borrow(place.clone(), BorrowKind::Exclusive) {
                                    Ok(id) => {
                                        active_borrows.push(id);
                                        if let Some(origin) = self.reference_origin(&place) {
                                            active_origins.push((origin, expr_span(argument)));
                                        }
                                    },
                                    Err(error) => self.error(
                                        error.to_string().replace(&place.root, place.root.split('#').next().unwrap_or(&place.root)),
                                        expr_span(argument),
                                    ),
                                }
                            } else {
                                self.error("mutating collection built-in requires a mutable named place", expr_span(argument));
                            }
                        } else {
                            self.read_expression(argument);
                        }
                        continue;
                    }
                    if let Expr::Unary { operator, operand, .. } = argument {
                        if *operator == crate::lexer::TokenKind::Ampersand || *operator == crate::lexer::TokenKind::Mut {
                            if let Some(place) = self.place(operand) {
                                let kind = if *operator == crate::lexer::TokenKind::Mut {
                                    if !self.is_mutable_place(&place) {
                                        self.error(format!("cannot mutably borrow immutable binding '{}'", place.root.split('#').next().unwrap_or(&place.root)), expr_span(argument));
                                        continue;
                                    }
                                    BorrowKind::Exclusive
                                } else {
                                    BorrowKind::Shared
                                };
                                match self.state.borrow(place.clone(), kind) {
                                    Ok(id) => {
                                        active_borrows.push(id);
                                        if let Some(origin) = self.reference_origin(&place) {
                                            active_origins.push((origin, expr_span(argument)));
                                        }
                                    },
                                    Err(error) => self.error(error.to_string().replace(&place.root, place.root.split('#').next().unwrap_or(&place.root)), expr_span(argument)),
                                }
                            } else { self.error("borrow requires a named place", expr_span(argument)); }
                        } else { self.transfer(argument); }
                    } else {
                        let origins = self.reference_origins_of_expr(argument);
                        if origins.is_empty() {
                            self.transfer(argument);
                        } else {
                            self.transfer(argument);
                            let expects_mutable = match callee.as_ref() {
                                Expr::Identifier { name, .. } => self.function_parameter_mutability.get(name)
                                    .and_then(|modes| modes.get(argument_index)).copied().unwrap_or(false),
                                _ => false,
                            };
                            let kind = if expects_mutable { BorrowKind::Exclusive } else { BorrowKind::Shared };
                            for origin in origins {
                                let place = Self::place_for_origin(&origin);
                                if expects_mutable && !self.is_mutable_place(&place) {
                                    self.error(
                                        format!("cannot exclusively borrow immutable reference origin '{}'", place.root.split('#').next().unwrap_or(&place.root)),
                                        expr_span(argument),
                                    );
                                    continue;
                                }
                                match self.state.borrow(place, kind) {
                                    Ok(id) => {
                                        active_borrows.push(id);
                                        active_origins.push((origin, expr_span(argument)));
                                    }
                                    Err(error) => self.error(error.to_string(), expr_span(argument)),
                                }
                            }
                        }
                    }
                }
                for (origin, origin_span) in &active_origins {
                    if !self.origin_is_live(origin) {
                        self.error(
                            format!("reference origin {} does not outlive this call", Self::origin_description(origin)),
                            *origin_span,
                        );
                    }
                }
                if let Err(error) = self.state.release_scope(&active_borrows) {
                    self.error(format!("failed to close call borrow scope: {error}"), *span);
                }

                // Empty lists begin with an unknown element kind. Keep the
                // ownership model in sync with first-push type inference so
                // pop()/index projections are not incorrectly treated as Copy.
                if matches!(callee.as_ref(), Expr::Identifier { name, .. } if name == "push") {
                    if let [Expr::Identifier { name, .. }, value] = arguments.as_slice() {
                        let pushed_kind = self.kind_of(value);
                        if let Some(scope) = self.scopes.iter_mut().rev().find(|scope| scope.contains_key(name)) {
                            if let Some(ValueKind::List(element)) = scope.get_mut(name) {
                                **element = if matches!(**element, ValueKind::Unknown) {
                                    pushed_kind
                                } else {
                                    join_value_kinds((**element).clone(), pushed_kind)
                                };
                            }
                        }
                    }
                }
            }
            Expr::List { elements, .. } | Expr::Tuple { elements, .. } => {
                for element in elements { self.read_expression(element); }
            }
            Expr::Dict { entries, .. } => for (key, value) in entries { self.read_expression(key); self.read_expression(value); },
            Expr::Member { object, .. } => self.read_expression(object),
            Expr::Index { object, index, .. } => { self.read_expression(object); self.read_expression(index); }
            _ => {}
        }
    }

    fn statement(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { name, mutable, value, .. } => {
                if let Some(value) = value {
                    let kind = self.kind_of(value);
                    self.transfer(value);
                    self.bind(name, kind, *mutable);
                } else {
                    self.bind(name, ValueKind::Copy, *mutable);
                }
            }
            Stmt::Assign { target, value, .. } => {
                self.transfer(value);
                if let Some(place) = self.place(target) { self.state.reinitialize(&place); }
                if let Expr::Identifier { name, .. } = target {
                    let kind = self.kind_of(value);
                    if let Some(scope) = self.scopes.iter_mut().rev().find(|s| s.contains_key(name)) {
                        scope.insert(name.clone(), kind);
                    }
                }
            }
            Stmt::Expression { expression, .. } => self.read_expression(expression),
            Stmt::Return { value: Some(value), span } => {
                let expects_reference = self.reference_returns.last().copied().unwrap_or(false);
                if expects_reference {
                    if self.current_functions.last().is_some_and(|name| self.ambiguous_reference_returns.contains(name)) {
                        self.error("reference return has multiple possible input origins; all return paths must use the same input reference", *span);
                    }
                    let origins = self.reference_origins_of_expr(value);
                    if origins.is_empty() {
                        self.error(
                            "reference return must originate from a reference parameter; local values and temporaries cannot escape",
                            *span,
                        );
                    }
                    for origin in origins {
                        match origin {
                            origin @ ReferenceOrigin::Parameter { .. } if self.origin_is_live(&origin) => {}
                            origin => self.error(
                                format!("returned reference would outlive its {} origin", Self::origin_description(&origin)),
                                *span,
                            ),
                        }
                    }
                } else if let Expr::Unary { operator, operand, .. } = value {
                    if matches!(operator, crate::lexer::TokenKind::Ampersand | crate::lexer::TokenKind::Mut) {
                        let origin = self.place(operand).and_then(|place| self.reference_origin(&place));
                        let message = match origin {
                            Some(origin) => format!("cannot return a reference to {}; its owner does not outlive this function", Self::origin_description(&origin)),
                            None => "cannot return a reference to a local value or temporary".to_owned(),
                        };
                        self.error(message, *span);
                    } else { self.transfer(value); }
                } else { self.transfer(value); }
            },
            Stmt::Raise { value, .. } => self.read_expression(value),
            Stmt::Function { name, params, return_type, body, span } => {
                if self.incomplete_reference_returns.contains(name) {
                    self.error("reference-returning function does not return a reference on every normal control-flow path", *span);
                }
                self.scopes.push(HashMap::new());
                self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                self.current_functions.push(name.clone());
                self.reference_returns.push(return_type.as_ref().is_some_and(|ty| ty.name.starts_with('&')));
                for parameter in params {
                    let parameter_type = parameter.ty.name.as_str();
                    let referent_type = crate::parser::reference_type_parts(parameter_type)
                        .map(|(_, _, referent)| referent)
                        .unwrap_or(parameter_type);
                    let kind = ValueKind::from_type_name(referent_type);
                    let id = self.bind(&parameter.name, kind, true);
                    if parameter_type.starts_with('&') {
                        self.reference_origins.insert(id, ReferenceOrigin::Parameter {
                            binding_id: id,
                            function: name.clone(),
                            parameter: parameter.name.clone(),
                            owner_name: parameter.name.clone(),
                        });
                    }
                }
                let outer_state = std::mem::take(&mut self.state);
                for child in body { self.statement(child); }
                self.state = outer_state;
                for parameter in params {
                    if let Some(id) = self.binding_ids.last().and_then(|scope| scope.get(&parameter.name)) {
                        self.reference_origins.remove(id);
                    }
                }
                self.reference_returns.pop();
                self.current_functions.pop();
                self.close_scope(*span);
            }
            Stmt::If { condition, then_body, else_body, span } => {
                self.read_expression(condition);
                let before = self.state.clone();
                self.scopes.push(HashMap::new());
                self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                for child in then_body { self.statement(child); }
                self.close_scope(*span);
                let left = self.state.clone();
                self.state = before.clone();
                if let Some(body) = else_body {
                    self.scopes.push(HashMap::new());
                    self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                    for child in body { self.statement(child); }
                    self.scopes.pop();
                    self.mutable_scopes.pop();
                self.binding_ids.pop();
                }
                self.state = OwnershipState::join(&left, &self.state);
            }
            Stmt::While { condition, body, span } => {
                self.read_expression(condition);
                let before = self.state.clone();
                self.scopes.push(HashMap::new());
                self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                for child in body { self.statement(child); }
                self.close_scope(*span);
                self.state = OwnershipState::join(&before, &self.state);
            }
            Stmt::For { name, iterable, body, span } => {
                self.read_expression(iterable);
                let item_kind = match self.kind_of(iterable) {
                    ValueKind::List(element) => *element,
                    ValueKind::Tuple(elements) if elements.iter().all(|kind| !kind.owns_data()) => ValueKind::Copy,
                    ValueKind::Tuple(_) => ValueKind::UnknownOwned,
                    ValueKind::Dict(_) | ValueKind::Owned => ValueKind::Owned,
                    ValueKind::Unknown | ValueKind::UnknownOwned => ValueKind::UnknownOwned,
                    ValueKind::Copy => ValueKind::Copy,
                };
                self.scopes.push(HashMap::new());
                self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                self.bind(name, item_kind, false);
                for child in body { self.statement(child); }
                self.close_scope(*span);
            }
            Stmt::Try { body, catch_name, catch_body, span } => {
                for child in body { self.statement(child); }
                self.scopes.push(HashMap::new());
                self.mutable_scopes.push(HashSet::new());
                self.binding_ids.push(HashMap::new());
                self.bind(catch_name, ValueKind::Copy, false);
                for child in catch_body { self.statement(child); }
                self.close_scope(*span);
            }
            Stmt::Import { .. } | Stmt::Return { value: None, .. } => {}
        }
    }
}

fn expr_span(expr: &Expr) -> Span {
    match expr {
        Expr::Identifier { span, .. } | Expr::Integer { span, .. } | Expr::Float { span, .. }
        | Expr::String { span, .. } | Expr::Boolean { span, .. } | Expr::List { span, .. }
        | Expr::Dict { span, .. } | Expr::Tuple { span, .. } | Expr::Unary { span, .. }
        | Expr::Binary { span, .. } | Expr::Call { span, .. } | Expr::Member { span, .. }
        | Expr::Index { span, .. } => *span,
    }
}

#[cfg(test)]
mod tests {
    use super::check_program;
    use crate::{lexer::tokenize, parser::parse};

    fn check(source: &str) -> Result<(), Vec<super::SourceOwnershipError>> {
        let tokens = tokenize(source).unwrap();
        let program = parse(&tokens).unwrap();
        check_program(&program)
    }

    #[test]
    fn shadowed_bindings_have_independent_ownership_state() {
        assert!(check("let item = \"outer\"\nif true:\n    let item = \"inner\"\n    let moved = item\n    print(item)\nprint(item)\n").is_err());
        assert!(check("let item = \"outer\"\nif true:\n    let item = \"inner\"\n    let moved = item\nprint(item)\n").is_ok());
    }

    #[test]
    fn rejects_use_after_move_from_binding_initializer() {
        let errors = check("let first = \"owned\"\nlet second = first\nprint(first)\n").unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("use of moved value 'first'")));
    }

    #[test]
    fn permits_copy_values_to_be_reused() {
        assert!(check("let first = 10\nlet second = first\nprint(first)\n").is_ok());
    }

    #[test]
    fn function_bodies_have_independent_ownership_state() {
        assert!(check("let name = \"outer\"\nfunction consume(value: String):\n    print(value)\nprint(name)\n").is_ok());
    }

    #[test]
    fn moving_nested_list_element_marks_only_that_projection_moved() {
        let errors = check("mut matrix: List<List<String>> = [[\"owned\"]]\nlet row = matrix[0]\nprint(matrix[0])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'matrix'")));
        assert!(check("mut numbers: List<Int> = [1, 2]\nlet first = numbers[0]\nprint(numbers[0])\n").is_ok());
    }

    #[test]
    fn moving_nested_dictionary_value_tracks_its_projection() {
        let errors = check("mut records: Dict<String, List<String>> = {\"items\": [\"owned\"]}\nlet items = records[\"items\"]\nprint(records[\"items\"])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'records'")));
    }

    #[test]
    fn heterogeneous_list_elements_are_joined_conservatively() {
        let errors = check("let values = [1, \"owned\"]\nlet first = values[0]\nprint(values[0])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'values'")));
        assert!(check("let values = [1, 2, 3]\nlet first = values[0]\nprint(values[0])\n").is_ok());
    }

    #[test]
    fn heterogeneous_dictionary_values_are_joined_conservatively() {
        let errors = check("let values = {\"number\": 1, \"text\": \"owned\"}\nlet first = values[\"number\"]\nprint(values[\"number\"])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'values'")));
    }

    #[test]
    fn tuple_element_ownership_uses_the_selected_element_type() {
        let errors = check("let pair: Tuple<Int, List<String>> = (1, [\"owned\"])\nlet items = pair[1]\nprint(pair[1])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'pair'")));
        assert!(check("let pair: Tuple<Int, String> = (1, \"copy\")\nlet number = pair[0]\nprint(pair[0])\n").is_ok());
    }

    #[test]
    fn function_return_annotations_preserve_nested_collection_ownership() {
        assert!(check("function build() -> List<List<String>>:\n    return [[\"owned\"]]\nlet rows = build()\nlet row = rows[0]\nprint(rows[0])\n").is_err());
    }

    #[test]
    fn empty_list_push_inference_preserves_element_ownership() {
        let errors = check("let items = []\npush(items, \"owned\")\nlet first = pop(items)\nlet second = first\nprint(first)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'first'")));

        assert!(check("let items = []\npush(items, 7)\nlet first = pop(items)\nprint(first)\nprint(first)\n").is_ok());
    }

    #[test]
    fn unannotated_function_results_are_treated_as_owned() {
        let errors = check("function build():\n    return [\"owned\"]\nlet items = build()\nlet item = items[0]\nprint(items[0])\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'items'")));
    }

    #[test]
    fn unknown_values_are_not_assumed_copyable() {
        let errors = check("let external = source.value\nlet moved = external\nprint(external)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'external'")));
        assert!(check("let count = 10\nlet copy = count\nprint(count)\n").is_ok());
    }

    #[test]
    fn loop_bindings_preserve_element_ownership_kinds() {
        let errors = check("let matrix: List<List<String>> = [[\"owned\"]]\nfor row in matrix:\n    let extracted = row\n    print(row)\n").unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("use of moved value 'row'")));
        assert!(check("for number in [1, 2]:\n    let copy = number\n    print(number)\n").is_ok());
    }

    #[test]
    fn mutable_reference_parameter_can_be_reborrowed_exclusively() {
        assert!(check("function increment(value: Int):\n    value = value + 1\nfunction twice(value: Int):\n    increment(&mut value)\n    increment(&mut value)\nmut count = 5\ntwice(&mut count)\n").is_ok());
    }

    #[test]
    fn ai_calls_borrow_prompt_text_without_moving_it() {
        assert!(check("let prompt = \"explain ownership\"\nai.text.generate(prompt)\nprint(prompt)\n").is_ok());
    }

    #[test]
    fn network_calls_borrow_string_arguments_without_moving_them() {
        assert!(check("let address = \"127.0.0.1:80\"\nlet payload = \"hello\"\nnet.tcp.request(address, payload, 1000)\nprint(address)\nprint(payload)\n").is_ok());
    }

    #[test]
    fn namespaced_collection_mutators_take_temporary_exclusive_access() {
        assert!(check("let items = [1]\nstd.collections.push(items, 2)\nstd.collections.pop(items)\nstd.collections.remove(items, 0)\n").is_ok());
    }
    #[test]
    fn collection_mutators_take_temporary_exclusive_access() {
        assert!(check("let items = [1]\npush(items, 2)\npop(items)\nremove(items, 0)\n").is_ok());
        assert!(check("mut items = [1]\npush(items, 2)\npop(items)\nremove(items, 0)\n").is_ok());
    }


    #[test]
    fn shared_borrows_remain_active_while_later_arguments_are_evaluated() {
        assert!(check(
            "function consume(value: String):\n    print(value)\nfunction combine(first: String, second: String):\n    print(first)\n    print(second)\nlet value = \"shared\"\ncombine(&value, consume(&value))\n"
        ).is_ok());
    }

    #[test]
    fn exclusive_and_shared_borrows_conflict_within_one_call() {
        let errors = check(
            "function combine(first: String, second: String):\n    print(first)\n    print(second)\nmut value = \"shared\"\ncombine(&mut value, &value)\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("conflicting") || error.message.contains("borrow")));
    }

    #[test]
    fn sequential_mutable_borrows_end_at_each_call_boundary() {
        assert!(check(
            "function update(value: String):\n    print(value)\nmut value = \"owned\"\nupdate(&mut value)\nupdate(&mut value)\nlet moved = value\n"
        ).is_ok());
    }

    #[test]
    fn references_cannot_be_stored_or_captured_in_aggregates() {
        assert!(check("let value = \"owned\"\nlet alias = &value\n").is_err());
        assert!(check("let value = \"owned\"\nlet aliases = [&value]\n").is_err());
        assert!(check("let value = \"owned\"\nlet aliases = (&value,)\n").is_err());
    }

    #[test]
    fn reference_return_origin_must_be_an_input_parameter() {
        assert!(check(
            "function forward(value: &String) -> &String:\n    return value\n"
        ).is_ok());

        let local = check(
            "function escape(value: &String) -> &String:\n    let local = \"temporary\"\n    return &local\n"
        ).unwrap_err();
        assert!(local.iter().any(|error| error.message.contains("returned reference would outlive its local owner")));

        let owned_parameter = check(
            "function invalid(value: String) -> &String:\n    return value\n"
        ).unwrap_err();
        assert!(owned_parameter.iter().any(|error| error.message.contains("returned reference would outlive its local owner")));
    }

    #[test]
    fn reference_return_requires_every_normal_path_to_return() {
        let errors = check(
            "function maybe(flag: Bool, value: &String) -> &String:\n    if flag:\n        return value\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("does not return a reference on every normal control-flow path")));
    }

    #[test]
    fn named_reference_return_origin_selects_the_matching_lifetime_parameter() {
        assert!(check(
            "function select(first: &'a String, second: &'b String) -> &'a String:\n    return first\n"
        ).is_ok());
        let errors = check(
            "function invalid(first: &'a String, second: &'b String) -> &'a String:\n    return second\n"
        ).unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn reference_return_origin_is_joined_across_control_flow_paths() {
        assert!(check(
            "function choose(flag: Bool, first: &String, second: &String) -> &String:\n    if flag:\n        return first\n    else:\n        return first\nfunction consume(value: &String):\n    print(value)\nlet message = \"stable\"\nconsume(choose(true, &message, &message))\n"
        ).is_ok());

        let errors = check(
            "function choose(flag: Bool, first: &String, second: &String) -> &String:\n    if flag:\n        return first\n    else:\n        return second\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("multiple possible input origins")));
    }

    #[test]
    fn returned_reference_borrow_remains_active_for_the_outer_call() {
        let errors = check(
            "function shared(value: &String) -> &String:\n    return value\nfunction conflict(first: &mut String, second: &String):\n    print(second)\nmut message = \"alive\"\nconflict(&mut message, shared(&message))\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("conflicting borrow")));

        assert!(check(
            "function shared(value: &String) -> &String:\n    return value\nfunction consume(value: &String):\n    print(value)\nlet message = \"alive\"\nconsume(shared(&message))\n"
        ).is_ok());
    }

    #[test]
    fn returned_reference_origin_survives_multiple_forwarding_functions() {
        assert!(check(
            "function first(value: &String) -> &String:\n    return value\nfunction second(value: &String) -> &String:\n    return first(value)\nfunction third(value: &String) -> &String:\n    return second(value)\n"
        ).is_ok());
        let errors = check(
            "function first(value: &String) -> &String:\n    return value\nfunction invalid(value: &String) -> &String:\n    let local = \"owned\"\n    return first(&local)\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("returned reference would outlive its local owner")));
    }

    #[test]
    fn forwarded_reference_keeps_its_original_parameter_provenance() {
        assert!(check(
            "function inspect(value: &String):\n    print(value)\nfunction forward(value: &String):\n    inspect(&value)\nlet message = \"stable\"\nforward(&message)\n"
        ).is_ok());
    }

    #[test]
    fn references_cannot_escape_through_function_returns() {
        assert!(check(
            "function escape(value: String):\n    return &value\n"
        ).is_err());
    }

    #[test]
    fn named_lifetime_returns_support_multiple_input_origins() {
        assert!(check(
            "function choose(flag: Bool, first: &'a String, second: &'a String) -> &'a String:\n    if flag:\n        return first\n    else:\n        return second\nfunction consume(value: &'a String):\n    print(value)\nlet left = \"left\"\nlet right = \"right\"\nconsume(choose(true, &left, &right))\n"
        ).is_ok());

        let unnamed = check(
            "function choose(flag: Bool, first: &String, second: &String) -> &String:\n    if flag:\n        return first\n    else:\n        return second\n"
        ).unwrap_err();
        assert!(unnamed.iter().any(|error| error.message.contains("multiple possible input origins")));
    }

    #[test]
    fn multi_origin_lifetime_borrows_every_possible_owner() {
        let errors = check(
            "function choose(flag: Bool, first: &'a mut String, second: &'a mut String) -> &'a mut String:\n    if flag:\n        return first\n    else:\n        return second\nfunction conflict(first: &'a mut String, second: &'a String):\n    print(second)\nmut left = \"left\"\nmut right = \"right\"\nconflict(choose(true, &mut left, &mut right), &left)\n"
        ).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("conflicting borrow")));
    }

    #[test]
    fn multi_origin_lifetimes_propagate_through_forwarding_functions() {
        assert!(check(
            "function choose(flag: Bool, first: &'a String, second: &'a String) -> &'a String:\n    if flag:\n        return first\n    else:\n        return second\nfunction forward(flag: Bool, left: &'a String, right: &'a String) -> &'a String:\n    return choose(flag, left, right)\nfunction consume(value: &'a String):\n    print(value)\nlet left = \"left\"\nlet right = \"right\"\nconsume(forward(false, &left, &right))\n"
        ).is_ok());
    }

}
