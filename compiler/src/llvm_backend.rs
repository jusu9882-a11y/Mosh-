//! LLVM IR backend for the supported integer, Float, and conditional-control-flow subset.
//!
//! This deliberately rejects unsupported AST nodes instead of silently compiling
//! them with different semantics. The interpreter remains the complete runtime.

use crate::lexer::TokenKind;
use crate::llvm_types::NativeType;
use crate::parser::{Expr, Program, Stmt};
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenError {
    pub message: String,
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodegenError {}

/// Resolve source-level numeric types through the shared LLVM type model.
fn native_numeric_type(name: &str) -> Option<NativeType> {
    match NativeType::from_mosh_name(name) {
        Some(kind @ (NativeType::Int | NativeType::Float)) => Some(kind),
        _ => None,
    }
}

fn is_float_type_name(name: &str) -> bool {
    native_numeric_type(name) == Some(NativeType::Float)
}

#[derive(Clone, Debug)]
struct FunctionSignature {
    parameters: Vec<bool>,
    returns_float: bool,
}

#[derive(Default)]
struct FunctionEmitter {
    body: String,
    variables: HashMap<String, String>,
    float_variables: HashMap<String, String>,
    next_value: usize,
    next_slot: usize,
    next_guard: usize,
    next_block: usize,
    terminated: bool,
    function_signatures: HashMap<String, FunctionSignature>,
    return_i32: bool,
    return_float: bool,
}

impl FunctionEmitter {
    fn is_float_expr(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Float { .. } => true,
            Expr::Identifier { name, .. } => self.float_variables.contains_key(name),
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Identifier { name, .. } => self.function_signatures.get(name).is_some_and(|signature| signature.returns_float),
                _ => false,
            },
            Expr::Unary { operator: TokenKind::Minus, operand, .. } => self.is_float_expr(operand),
            Expr::Binary { left, right, operator, .. } if matches!(operator, TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash) => self.is_float_expr(left) || self.is_float_expr(right),
            _ => false,
        }
    }

    fn emit_float_expr(&mut self, expr: &Expr) -> Result<String, CodegenError> {
        match expr {
            Expr::Float { value, .. } => {
                let parsed = value.parse::<f64>().map_err(|_| CodegenError { message: format!("invalid floating-point literal '{value}'") })?;
                if !parsed.is_finite() { return Err(CodegenError { message: "non-finite Float literals are not supported by the LLVM backend".into() }); }
                Ok(format!("{:.17e}", parsed))
            }
            Expr::Integer { value, .. } => {
                let parsed = value.parse::<i64>().map_err(|_| CodegenError { message: format!("integer literal '{value}' is outside the i64 range") })?;
                let converted = self.temporary();
                writeln!(self.body, "  {converted} = sitofp i64 {parsed} to double").unwrap();
                Ok(converted)
            }
            Expr::Identifier { name, .. } => {
                let slot = self.float_variables.get(name).cloned().ok_or_else(|| CodegenError { message: format!("unknown Float local '{name}' in LLVM backend") })?;
                let result = self.temporary();
                writeln!(self.body, "  {result} = load double, ptr {slot}, align 8").unwrap();
                Ok(result)
            }
            Expr::Call { callee, arguments, .. } => {
                let Expr::Identifier { name, .. } = callee.as_ref() else {
                    return Err(CodegenError { message: "LLVM backend supports calls only to named user-defined functions".into() });
                };
                let signature = self.function_signatures.get(name).cloned().ok_or_else(|| CodegenError { message: format!("unknown function '{name}' in LLVM backend") })?;
                if !signature.returns_float {
                    return Err(CodegenError { message: format!("function '{name}' does not return Float") });
                }
                if arguments.len() != signature.parameters.len() {
                    return Err(CodegenError { message: format!("function '{name}' expects {} arguments, got {}", signature.parameters.len(), arguments.len()) });
                }
                let mut rendered = Vec::with_capacity(arguments.len());
                for (argument, expects_float) in arguments.iter().zip(signature.parameters.iter()) {
                    if *expects_float {
                        let value = self.emit_float_expr(argument)?;
                        rendered.push(format!("double {value}"));
                    } else {
                        if self.is_float_expr(argument) {
                            return Err(CodegenError { message: format!("Float argument passed to Int parameter of function '{name}'") });
                        }
                        let value = self.emit_expr(argument)?;
                        rendered.push(format!("i64 {value}"));
                    }
                }
                let result = self.temporary();
                writeln!(self.body, "  {result} = call double @{name}({})", rendered.join(", ")).unwrap();
                Ok(result)
            }
            Expr::Unary { operator: TokenKind::Minus, operand, .. } => {
                let operand = self.emit_float_expr(operand)?;
                let result = self.temporary();
                writeln!(self.body, "  {result} = fneg double {operand}").unwrap();
                Ok(result)
            }
            Expr::Binary { left, operator, right, .. } if matches!(operator, TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash) => {
                let left = self.emit_float_expr(left)?;
                let right = self.emit_float_expr(right)?;
                let op = match operator { TokenKind::Plus => "fadd", TokenKind::Minus => "fsub", TokenKind::Star => "fmul", TokenKind::Slash => "fdiv", _ => unreachable!() };
                let result = self.temporary();
                writeln!(self.body, "  {result} = {op} double {left}, {right}").unwrap();
                Ok(result)
            }
            _ => Err(CodegenError { message: format!("expression {expr:?} is not supported in Float LLVM expressions") }),
        }
    }
    fn temporary(&mut self) -> String {
        let name = format!("%v{}", self.next_value);
        self.next_value += 1;
        name
    }

    fn emit_expr(&mut self, expr: &Expr) -> Result<String, CodegenError> {
        match expr {
            Expr::Boolean { value, .. } => Ok(if *value { "1".into() } else { "0".into() }),
            Expr::Integer { value, .. } => {
                let value = value.parse::<i64>().map_err(|_| CodegenError {
                    message: format!("integer literal '{value}' is outside the i64 range"),
                })?;
                Ok(value.to_string())
            }
            Expr::Identifier { name, .. } => {
                let slot = self.variables.get(name).cloned().ok_or_else(|| CodegenError {
                    message: format!("unknown local '{name}' in LLVM backend"),
                })?;
                let result = self.temporary();
                writeln!(self.body, "  {result} = load i64, ptr {slot}, align 8").unwrap();
                Ok(result)
            }
            Expr::Unary { operator: TokenKind::Minus, operand, .. } => {
                let operand = self.emit_expr(operand)?;
                let result = self.temporary();
                writeln!(self.body, "  {result} = sub i64 0, {operand}").unwrap();
                Ok(result)
            }
            Expr::Unary { operator: TokenKind::Bang, operand, .. } => {
                let operand = self.emit_expr(operand)?;
                let bit = self.temporary();
                writeln!(self.body, "  {bit} = icmp eq i64 {operand}, 0").unwrap();
                let result = self.temporary();
                writeln!(self.body, "  {result} = zext i1 {bit} to i64").unwrap();
                Ok(result)
            }
            Expr::Call { callee, arguments, .. } => {
                let Expr::Identifier { name, .. } = callee.as_ref() else {
                    return Err(CodegenError { message: "LLVM backend supports calls only to named user-defined functions".into() });
                };
                let signature = self.function_signatures.get(name).cloned().ok_or_else(|| CodegenError { message: format!("unknown function '{name}' in LLVM backend") })?;
                if signature.returns_float {
                    return Err(CodegenError { message: format!("function '{name}' returns Float and cannot be used as an Int expression") });
                }
                if arguments.len() != signature.parameters.len() {
                    return Err(CodegenError { message: format!("function '{name}' expects {} arguments, got {}", signature.parameters.len(), arguments.len()) });
                }
                let mut rendered = Vec::with_capacity(arguments.len());
                for (argument, expects_float) in arguments.iter().zip(signature.parameters.iter()) {
                    if *expects_float {
                        let value = self.emit_float_expr(argument)?;
                        rendered.push(format!("double {value}"));
                    } else {
                        if self.is_float_expr(argument) {
                            return Err(CodegenError { message: format!("Float argument passed to Int parameter of function '{name}'") });
                        }
                        let value = self.emit_expr(argument)?;
                        rendered.push(format!("i64 {value}"));
                    }
                }
                let result = self.temporary();
                writeln!(self.body, "  {result} = call i64 @{name}({})", rendered.join(", ")).unwrap();
                Ok(result)
            }
            Expr::Binary { left, operator, right, .. } => {
                if matches!(operator, TokenKind::Ampersand | TokenKind::Pipe) {
                    // Mosh's '&' and '|' operators are short-circuit logical
                    // operators in the interpreter. Keep the RHS in its own
                    // block so calls and other side effects are not evaluated
                    // when the left operand determines the result.
                    let left_value = self.emit_expr(left)?;
                    let left_truth = self.temporary();
                    writeln!(self.body, "  {left_truth} = icmp ne i64 {left_value}, 0").unwrap();
                    let block = self.next_block;
                    self.next_block += 1;
                    let (rhs_label, short_label, short_value) = if *operator == TokenKind::Ampersand {
                        (format!("logic_rhs{block}"), format!("logic_short{block}"), 0)
                    } else {
                        (format!("logic_rhs{block}"), format!("logic_short{block}"), 1)
                    };
                    if *operator == TokenKind::Ampersand {
                        writeln!(self.body, "  br i1 {left_truth}, label %{rhs_label}, label %{short_label}").unwrap();
                    } else {
                        writeln!(self.body, "  br i1 {left_truth}, label %{short_label}, label %{rhs_label}").unwrap();
                    }
                    writeln!(self.body, "{short_label}:").unwrap();
                    writeln!(self.body, "  br label %logic_end{block}").unwrap();
                    writeln!(self.body, "{rhs_label}:").unwrap();
                    let right_value = self.emit_expr(right)?;
                    let right_truth = self.temporary();
                    writeln!(self.body, "  {right_truth} = icmp ne i64 {right_value}, 0").unwrap();
                    let right_bool = self.temporary();
                    writeln!(self.body, "  {right_bool} = zext i1 {right_truth} to i64").unwrap();
                    // The RHS may itself create blocks (for example, a guarded
                    // division or a nested logical expression). Terminate its
                    // final block explicitly before introducing the stable phi
                    // predecessor block.
                    writeln!(self.body, "  br label %logic_rhs_end{block}").unwrap();
                    writeln!(self.body, "logic_rhs_end{block}:").unwrap();
                    writeln!(self.body, "  br label %logic_end{block}").unwrap();
                    writeln!(self.body, "logic_end{block}:").unwrap();
                    let result = self.temporary();
                    writeln!(self.body, "  {result} = phi i64 [ {short_value}, %{short_label} ], [ {right_bool}, %logic_rhs_end{block} ]").unwrap();
                    return Ok(result);
                }
                let is_comparison = matches!(
                    operator,
                    TokenKind::Equal | TokenKind::NotEqual | TokenKind::Less
                        | TokenKind::LessEqual | TokenKind::Greater | TokenKind::GreaterEqual
                );
                if is_comparison && (self.is_float_expr(left) || self.is_float_expr(right)) {
                    let predicate = match operator {
                        TokenKind::Equal => "oeq",
                        TokenKind::NotEqual => "une",
                        TokenKind::Less => "olt",
                        TokenKind::LessEqual => "ole",
                        TokenKind::Greater => "ogt",
                        TokenKind::GreaterEqual => "oge",
                        _ => unreachable!(),
                    };
                    let lhs = self.emit_float_expr(left)?;
                    let rhs = self.emit_float_expr(right)?;
                    let bit = self.temporary();
                    writeln!(self.body, "  {bit} = fcmp {predicate} double {lhs}, {rhs}").unwrap();
                    let result = self.temporary();
                    writeln!(self.body, "  {result} = zext i1 {bit} to i64").unwrap();
                    return Ok(result);
                }
                let left = self.emit_expr(left)?;
                let right = self.emit_expr(right)?;
                let comparison = match operator {
                    TokenKind::Equal => Some("eq"),
                    TokenKind::NotEqual => Some("ne"),
                    TokenKind::Less => Some("slt"),
                    TokenKind::LessEqual => Some("sle"),
                    TokenKind::Greater => Some("sgt"),
                    TokenKind::GreaterEqual => Some("sge"),
                    _ => None,
                };
                if let Some(predicate) = comparison {
                    let bit = self.temporary();
                    writeln!(self.body, "  {bit} = icmp {predicate} i64 {left}, {right}").unwrap();
                    let result = self.temporary();
                    writeln!(self.body, "  {result} = zext i1 {bit} to i64").unwrap();
                    return Ok(result);
                }
                let instruction = match operator {
                    TokenKind::Plus => "add",
                    TokenKind::Minus => "sub",
                    TokenKind::Star => "mul",
                    TokenKind::Slash => "sdiv",
                    TokenKind::Percent => "srem",
                    _ => return Err(CodegenError {
                        message: format!("operator {operator:?} is not supported by the initial LLVM backend"),
                    }),
                };
                if matches!(operator, TokenKind::Slash | TokenKind::Percent) {
                    let guard = self.next_guard;
                    self.next_guard += 1;
                    let is_zero = self.temporary();
                    writeln!(self.body, "  {is_zero} = icmp eq i64 {right}, 0").unwrap();
                    writeln!(self.body, "  br i1 {is_zero}, label %div_zero{guard}, label %div_nonzero{guard}").unwrap();
                    writeln!(self.body, "div_zero{guard}:").unwrap();
                    self.body.push_str("  call void @llvm.trap()\n  unreachable\n");
                    writeln!(self.body, "div_nonzero{guard}:").unwrap();

                    // LLVM sdiv/srem are poison for MIN / -1 as well as
                    // division by zero. Trap explicitly to match checked
                    // integer arithmetic instead of emitting poison.
                    let is_min = self.temporary();
                    writeln!(self.body, "  {is_min} = icmp eq i64 {left}, -9223372036854775808").unwrap();
                    let is_negative_one = self.temporary();
                    writeln!(self.body, "  {is_negative_one} = icmp eq i64 {right}, -1").unwrap();
                    let is_overflow = self.temporary();
                    writeln!(self.body, "  {is_overflow} = and i1 {is_min}, {is_negative_one}").unwrap();
                    writeln!(self.body, "  br i1 {is_overflow}, label %div_overflow{guard}, label %div_ok{guard}").unwrap();
                    writeln!(self.body, "div_overflow{guard}:").unwrap();
                    self.body.push_str("  call void @llvm.trap()\n  unreachable\n");
                    writeln!(self.body, "div_ok{guard}:").unwrap();
                }
                let result = self.temporary();
                writeln!(self.body, "  {result} = {instruction} i64 {left}, {right}").unwrap();
                Ok(result)
            }
            _ => Err(CodegenError {
                message: format!("expression {expr:?} is not supported by the initial LLVM backend"),
            }),
        }
    }

    fn emit_condition(&mut self, expr: &Expr) -> Result<String, CodegenError> {
        if let Expr::Binary { left, operator, right, .. } = expr {
            let float_comparison = matches!(
                operator,
                TokenKind::Equal | TokenKind::NotEqual | TokenKind::Less
                    | TokenKind::LessEqual | TokenKind::Greater | TokenKind::GreaterEqual
            ) && (self.is_float_expr(left) || self.is_float_expr(right));
            if float_comparison {
                let predicate = match operator {
                    // Ordered comparisons match ordinary IEEE comparison behavior;
                    // not-equal is unordered-or-not-equal so NaN != x is true.
                    TokenKind::Equal => "oeq",
                    TokenKind::NotEqual => "une",
                    TokenKind::Less => "olt",
                    TokenKind::LessEqual => "ole",
                    TokenKind::Greater => "ogt",
                    TokenKind::GreaterEqual => "oge",
                    _ => unreachable!(),
                };
                let lhs = self.emit_float_expr(left)?;
                let rhs = self.emit_float_expr(right)?;
                let result = self.temporary();
                writeln!(self.body, "  {result} = fcmp {predicate} double {lhs}, {rhs}").unwrap();
                return Ok(result);
            }
            let predicate = match operator {
                TokenKind::Equal => "eq",
                TokenKind::NotEqual => "ne",
                TokenKind::Less => "slt",
                TokenKind::LessEqual => "sle",
                TokenKind::Greater => "sgt",
                TokenKind::GreaterEqual => "sge",
                _ => {
                    let value = self.emit_expr(expr)?;
                    let result = self.temporary();
                    writeln!(self.body, "  {result} = icmp ne i64 {value}, 0").unwrap();
                    return Ok(result);
                }
            };
            let lhs = self.emit_expr(left)?;
            let rhs = self.emit_expr(right)?;
            let result = self.temporary();
            writeln!(self.body, "  {result} = icmp {predicate} i64 {lhs}, {rhs}").unwrap();
            return Ok(result);
        }
        let value = self.emit_expr(expr)?;
        let result = self.temporary();
        writeln!(self.body, "  {result} = icmp ne i64 {value}, 0").unwrap();
        Ok(result)
    }

    fn emit_statement(&mut self, stmt: &Stmt) -> Result<(), CodegenError> {
        if self.terminated {
            return Err(CodegenError {
                message: "statement appears after an unconditional return".into(),
            });
        }
        match stmt {
            Stmt::If { condition, then_body, else_body, .. } => {
                let condition = self.emit_condition(condition)?;
                let block = self.next_block;
                self.next_block += 1;
                writeln!(self.body, "  br i1 {condition}, label %if_then{block}, label %if_else{block}").unwrap();

                let outer_variables = self.variables.clone();
                let outer_float_variables = self.float_variables.clone();
                writeln!(self.body, "if_then{block}:").unwrap();
                self.terminated = false;
                for statement in then_body {
                    self.emit_statement(statement)?;
                }
                let then_terminated = self.terminated;
                if !then_terminated {
                    writeln!(self.body, "  br label %if_end{block}").unwrap();
                }

                self.variables = outer_variables.clone();
                self.float_variables = outer_float_variables.clone();
                writeln!(self.body, "if_else{block}:").unwrap();
                self.terminated = false;
                if let Some(else_statements) = else_body {
                    for statement in else_statements {
                        self.emit_statement(statement)?;
                    }
                }
                let else_terminated = self.terminated;
                if !else_terminated {
                    writeln!(self.body, "  br label %if_end{block}").unwrap();
                }

                self.variables = outer_variables;
                self.float_variables = outer_float_variables;
                self.terminated = then_terminated && else_terminated;
                if !self.terminated {
                    writeln!(self.body, "if_end{block}:").unwrap();
                }
                Ok(())
            }
            Stmt::For { name, iterable, body, .. } => {
                if self.variables.contains_key(name) || self.float_variables.contains_key(name) {
                    return Err(CodegenError {
                        message: format!("for-loop variable '{name}' shadows an existing local"),
                    });
                }
                let outer_variables = self.variables.clone();
                let outer_float_variables = self.float_variables.clone();
                let slot = format!("%slot{}", self.next_slot);
                self.next_slot += 1;
                writeln!(self.body, "  {slot} = alloca i64, align 8").unwrap();
                self.variables.insert(name.clone(), slot.clone());

                match iterable {
                    Expr::List { elements, .. } | Expr::Tuple { elements, .. } => {
                        for element in elements {
                            if self.terminated { break; }
                            self.variables = outer_variables.clone();
                            self.float_variables = outer_float_variables.clone();
                            self.variables.insert(name.clone(), slot.clone());
                            let value = self.emit_expr(element)?;
                            writeln!(self.body, "  store i64 {value}, ptr {slot}, align 8").unwrap();
                            self.terminated = false;
                            for statement in body { self.emit_statement(statement)?; }
                        }
                    }
                    Expr::Call { callee, arguments, .. }
                        if matches!(callee.as_ref(), Expr::Identifier { name, .. } if name == "range") =>
                    {
                        if !(1..=3).contains(&arguments.len()) {
                            return Err(CodegenError { message: "range() expects one, two, or three integer arguments in LLVM for-loops".into() });
                        }
                        if arguments.iter().any(|argument| self.is_float_expr(argument)) {
                            return Err(CodegenError { message: "range() arguments must be integers in LLVM for-loops".into() });
                        }
                        let mut rendered = Vec::with_capacity(arguments.len());
                        for argument in arguments { rendered.push(self.emit_expr(argument)?); }
                        let (start, stop, step) = match rendered.as_slice() {
                            [stop] => ("0".to_string(), stop.clone(), "1".to_string()),
                            [start, stop] => (start.clone(), stop.clone(), "1".to_string()),
                            [start, stop, step] => (start.clone(), stop.clone(), step.clone()),
                            _ => unreachable!(),
                        };
                        let current_slot = format!("%slot{}", self.next_slot);
                        self.next_slot += 1;
                        let stop_slot = format!("%slot{}", self.next_slot);
                        self.next_slot += 1;
                        let step_slot = format!("%slot{}", self.next_slot);
                        self.next_slot += 1;
                        writeln!(self.body, "  {current_slot} = alloca i64, align 8").unwrap();
                        writeln!(self.body, "  {stop_slot} = alloca i64, align 8").unwrap();
                        writeln!(self.body, "  {step_slot} = alloca i64, align 8").unwrap();
                        writeln!(self.body, "  store i64 {start}, ptr {current_slot}, align 8").unwrap();
                        writeln!(self.body, "  store i64 {stop}, ptr {stop_slot}, align 8").unwrap();
                        writeln!(self.body, "  store i64 {step}, ptr {step_slot}, align 8").unwrap();

                        let block = self.next_block;
                        self.next_block += 1;
                        let zero = self.temporary();
                        writeln!(self.body, "  {zero} = icmp eq i64 {step}, 0").unwrap();
                        writeln!(self.body, "  br i1 {zero}, label %range_zero{block}, label %range_cond{block}").unwrap();
                        writeln!(self.body, "range_zero{block}:").unwrap();
                        self.body.push_str("  call void @llvm.trap()\n  unreachable\n");
                        writeln!(self.body, "range_cond{block}:").unwrap();
                        let current = self.temporary();
                        let limit = self.temporary();
                        let stride = self.temporary();
                        writeln!(self.body, "  {current} = load i64, ptr {current_slot}, align 8").unwrap();
                        writeln!(self.body, "  {limit} = load i64, ptr {stop_slot}, align 8").unwrap();
                        writeln!(self.body, "  {stride} = load i64, ptr {step_slot}, align 8").unwrap();
                        let positive = self.temporary();
                        let negative = self.temporary();
                        let ascending = self.temporary();
                        let descending = self.temporary();
                        let ascending_active = self.temporary();
                        let descending_active = self.temporary();
                        let in_range = self.temporary();
                        writeln!(self.body, "  {positive} = icmp sgt i64 {stride}, 0").unwrap();
                        writeln!(self.body, "  {negative} = icmp slt i64 {stride}, 0").unwrap();
                        writeln!(self.body, "  {ascending} = icmp slt i64 {current}, {limit}").unwrap();
                        writeln!(self.body, "  {descending} = icmp sgt i64 {current}, {limit}").unwrap();
                        writeln!(self.body, "  {ascending_active} = and i1 {positive}, {ascending}").unwrap();
                        writeln!(self.body, "  {descending_active} = and i1 {negative}, {descending}").unwrap();
                        writeln!(self.body, "  {in_range} = or i1 {ascending_active}, {descending_active}").unwrap();
                        writeln!(self.body, "  br i1 {in_range}, label %range_body{block}, label %range_end{block}").unwrap();
                        writeln!(self.body, "range_body{block}:").unwrap();
                        self.variables = outer_variables.clone();
                        self.float_variables = outer_float_variables.clone();
                        self.variables.insert(name.clone(), slot.clone());
                        writeln!(self.body, "  store i64 {current}, ptr {slot}, align 8").unwrap();
                        self.terminated = false;
                        for statement in body { self.emit_statement(statement)?; }
                        if !self.terminated {
                            let next = self.temporary();
                            let overflow = self.temporary();
                            let next_value = self.temporary();
                            writeln!(self.body, "  {next} = call {{ i64, i1 }} @llvm.sadd.with.overflow.i64(i64 {current}, i64 {stride})").unwrap();
                            writeln!(self.body, "  {next_value} = extractvalue {{ i64, i1 }} {next}, 0").unwrap();
                            writeln!(self.body, "  {overflow} = extractvalue {{ i64, i1 }} {next}, 1").unwrap();
                            writeln!(self.body, "  br i1 {overflow}, label %range_end{block}, label %range_store{block}").unwrap();
                            writeln!(self.body, "range_store{block}:").unwrap();
                            writeln!(self.body, "  store i64 {next_value}, ptr {current_slot}, align 8").unwrap();
                            writeln!(self.body, "  br label %range_cond{block}").unwrap();
                        }
                        writeln!(self.body, "range_end{block}:").unwrap();
                        self.terminated = false;
                    }
                    _ => return Err(CodegenError {
                        message: "LLVM backend supports for-loops over literal lists, tuples, and range() expressions; other dynamic collections require the native collection runtime".into(),
                    }),
                }
                self.variables = outer_variables;
                self.float_variables = outer_float_variables;
                Ok(())
            }
            Stmt::While { condition, body, .. } => {
                let block = self.next_block;
                self.next_block += 1;
                let outer_variables = self.variables.clone();
                let outer_float_variables = self.float_variables.clone();

                writeln!(self.body, "  br label %while_cond{block}").unwrap();
                writeln!(self.body, "while_cond{block}:").unwrap();
                let condition = self.emit_condition(condition)?;
                writeln!(self.body, "  br i1 {condition}, label %while_body{block}, label %while_end{block}").unwrap();

                writeln!(self.body, "while_body{block}:").unwrap();
                self.variables = outer_variables.clone();
                self.float_variables = outer_float_variables.clone();
                self.terminated = false;
                for statement in body {
                    self.emit_statement(statement)?;
                }
                if !self.terminated {
                    writeln!(self.body, "  br label %while_cond{block}").unwrap();
                }

                // The condition-false edge always reaches the exit block, even
                // when every path through the loop body returns.
                self.variables = outer_variables;
                self.float_variables = outer_float_variables;
                self.terminated = false;
                writeln!(self.body, "while_end{block}:").unwrap();
                Ok(())
            }
            Stmt::Let { name, value: Some(value), .. } => {
                if self.variables.contains_key(name) || self.float_variables.contains_key(name) {
                    return Err(CodegenError { message: format!("duplicate local '{name}'") });
                }
                let slot = format!("%slot{}", self.next_slot);
                self.next_slot += 1;
                if self.is_float_expr(value) {
                    let rendered = self.emit_float_expr(value)?;
                    writeln!(self.body, "  {slot} = alloca double, align 8").unwrap();
                    writeln!(self.body, "  store double {rendered}, ptr {slot}, align 8").unwrap();
                    self.float_variables.insert(name.clone(), slot);
                } else {
                    let rendered = self.emit_expr(value)?;
                    writeln!(self.body, "  {slot} = alloca i64, align 8").unwrap();
                    writeln!(self.body, "  store i64 {rendered}, ptr {slot}, align 8").unwrap();
                    self.variables.insert(name.clone(), slot);
                }
                Ok(())
            }
            Stmt::Let { name, value: None, .. } => Err(CodegenError {
                message: format!("local '{name}' has no initializer"),
            }),
            Stmt::Assign { target: Expr::Identifier { name, .. }, value, .. } => {
                if let Some(slot) = self.float_variables.get(name).cloned() {
                    if !self.is_float_expr(value) { return Err(CodegenError { message: format!("assignment to Float local '{name}' requires a Float-compatible expression") }); }
                    let rendered = self.emit_float_expr(value)?;
                    writeln!(self.body, "  store double {rendered}, ptr {slot}, align 8").unwrap();
                    return Ok(());
                }
                let slot = self.variables.get(name).cloned().ok_or_else(|| CodegenError { message: format!("assignment to unknown local '{name}'") })?;
                if self.is_float_expr(value) { return Err(CodegenError { message: format!("cannot assign a Float expression to Int local '{name}'") }); }
                let rendered = self.emit_expr(value)?;
                writeln!(self.body, "  store i64 {rendered}, ptr {slot}, align 8").unwrap();
                Ok(())
            }
            Stmt::Expression { expression, .. } => {
                let _ = self.emit_expr(expression)?;
                Ok(())
            }
            Stmt::Return { value: Some(value), .. } => {
                if self.return_float {
                    if !self.is_float_expr(value) {
                        return Err(CodegenError { message: "Int expression cannot be returned from a Float function".into() });
                    }
                    let rendered = self.emit_float_expr(value)?;
                    writeln!(self.body, "  ret double {rendered}").unwrap();
                } else {
                    if self.is_float_expr(value) {
                        return Err(CodegenError { message: "Float expression cannot be returned from an Int function".into() });
                    }
                    let rendered = self.emit_expr(value)?;
                    if self.return_i32 {
                        let narrowed = self.temporary();
                        writeln!(self.body, "  {narrowed} = trunc i64 {rendered} to i32").unwrap();
                        writeln!(self.body, "  ret i32 {narrowed}").unwrap();
                    } else { writeln!(self.body, "  ret i64 {rendered}").unwrap(); }
                }
                self.terminated = true;
                Ok(())
            }
            Stmt::Return { value: None, .. } => {
                if self.return_float {
                    return Err(CodegenError { message: "Float function must return a Float value".into() });
                }
                self.body.push_str(if self.return_i32 { "  ret i32 0\n" } else { "  ret i64 0\n" });
                self.terminated = true;
                Ok(())
            }
            _ => Err(CodegenError {
                message: format!("statement {stmt:?} is not supported by the initial LLVM backend"),
            }),
        }
    }
}

/// Lower a checked Mosh program to LLVM textual IR.
///
/// The initial backend lowers integer scalar functions, calls, arithmetic,
/// conditionals, while loops, and statically unrolled literal-list/tuple loops.
pub fn emit_module(program: &Program) -> Result<String, CodegenError> {
    let mut function_signatures = HashMap::new();
    for statement in &program.statements {
        if let Stmt::Function { name, params, return_type, .. } = statement {
            let signature = FunctionSignature {
                parameters: params.iter().map(|parameter| is_float_type_name(parameter.ty.name.as_str())).collect(),
                returns_float: return_type.as_ref().is_some_and(|ty| is_float_type_name(ty.name.as_str())),
            };
            if function_signatures.insert(name.clone(), signature).is_some() {
                return Err(CodegenError { message: format!("duplicate function '{name}'") });
            }
            let mut parameter_names = std::collections::HashSet::new();
            for parameter in params {
                if !parameter_names.insert(parameter.name.as_str()) {
                    return Err(CodegenError { message: format!("duplicate parameter '{}' in function '{name}'", parameter.name) });
                }
                if !native_numeric_type(parameter.ty.name.as_str()).is_some() {
                    return Err(CodegenError { message: format!("LLVM backend supports only Int/i64 and Float/f64 parameters; '{}' is unsupported", parameter.ty.name) });
                }
            }
            if let Some(ty) = return_type {
                if !native_numeric_type(ty.name.as_str()).is_some() {
                    return Err(CodegenError { message: format!("LLVM backend supports only Int/i64 and Float/f64 return types; '{}' is unsupported", ty.name) });
                }
            }
        }
    }

    let mut ir = String::from(
        "; Generated by Mosh. LLVM IR uses opaque pointers (LLVM 15+).\nsource_filename = \"mosh_module\"\n\ndeclare void @llvm.trap()\ndeclare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)\n\n",
    );

    for statement in &program.statements {
        let Stmt::Function { name, params, return_type, body, .. } = statement else {
            continue;
        };
        let mut function = FunctionEmitter {
            function_signatures: function_signatures.clone(),
            ..FunctionEmitter::default()
        };
        let mut arguments = Vec::with_capacity(params.len());
        for (index, parameter) in params.iter().enumerate() {
            let is_float = is_float_type_name(parameter.ty.name.as_str());
            let native_type = native_numeric_type(parameter.ty.name.as_str()).expect("validated numeric parameter type");
            let llvm_type = native_type.llvm_value_type();
            let alignment = native_type.alignment();
            arguments.push(format!("{llvm_type} %arg{index}"));
            let slot = format!("%slot{}", function.next_slot);
            function.next_slot += 1;
            writeln!(function.body, "  {slot} = alloca {llvm_type}, align {alignment}").unwrap();
            writeln!(function.body, "  store {llvm_type} %arg{index}, ptr {slot}, align {alignment}").unwrap();
            if is_float { function.float_variables.insert(parameter.name.clone(), slot); }
            else { function.variables.insert(parameter.name.clone(), slot); }
        }
        function.return_float = return_type.as_ref().is_some_and(|ty| matches!(ty.name.as_str(), "Float" | "f64" | "double"));
        for body_statement in body {
            function.emit_statement(body_statement)?;
        }
        if !function.terminated {
            if function.return_float { function.body.push_str("  ret double 0.0\n"); }
            else { function.body.push_str("  ret i64 0\n"); }
        }
        let llvm_return = if function.return_float { "double" } else { "i64" };
        writeln!(ir, "define {llvm_return} @{name}({}) {{", arguments.join(", ")).unwrap();
        ir.push_str("entry:\n");
        ir.push_str(&function.body);
        ir.push_str("}\n\n");
    }

    let mut main = FunctionEmitter {
        function_signatures,
        return_i32: true,
        ..FunctionEmitter::default()
    };
    for statement in &program.statements {
        if matches!(statement, Stmt::Function { .. }) {
            continue;
        }
        main.emit_statement(statement)?;
    }
    if !main.terminated {
        main.body.push_str("  ret i32 0\n");
    }
    ir.push_str("define i32 @main() {\nentry:\n");
    ir.push_str(&main.body);
    ir.push_str("}\n");
    Ok(ir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer, parser};

    fn lower(source: &str) -> Result<String, CodegenError> {
        let tokens = lexer::tokenize(source).unwrap();
        let program = parser::parse(&tokens).unwrap();
        emit_module(&program)
    }


    #[test]
    fn lowers_float_literals_locals_arithmetic_and_assignments() {
        let ir = lower(r#"let first = 1.5
let second = first + 2
second = second * 3.0
return 0
"#).unwrap();
        assert!(ir.contains("alloca double, align 8"));
        assert!(ir.contains("store double"));
        assert!(ir.contains("load double"));
        assert!(ir.contains("sitofp i64 2 to double"));
        assert!(ir.contains("fadd double"));
        assert!(ir.contains("fmul double"));
    }

    #[test]
    fn rejects_float_to_integer_assignment_and_float_returns() {
        let assignment = lower(r#"let count = 2
count = 1.5
"#).unwrap_err();
        assert!(assignment.message.contains("cannot assign a Float expression"));
        let function_return = lower(r#"function value() -> Int:
    return 2.5
"#).unwrap_err();
        assert!(function_return.message.contains("Float expression cannot be returned from an Int function"));
    }

    #[test]
    fn lowers_float_comparisons_in_control_flow_conditions() {
        let ir = lower(r#"let temperature = 36.5
if temperature > 37.0:
    return 1
else:
    return 0
"#).unwrap();
        assert!(ir.contains("fcmp ogt double"));
        assert!(ir.contains("br i1"));

        let mixed = lower(r#"let temperature = 36.5
if temperature >= 36:
    return 1
return 0
"#).unwrap();
        assert!(mixed.contains("sitofp i64 36 to double"));
        assert!(mixed.contains("fcmp oge double"));
    }

    #[test]
    fn lowers_all_float_comparison_predicates() {
        let ir = lower(r#"let value = 1.25
if value == 1.25:
    let a = 1
if value != 2.0:
    let b = 1
if value < 2.0:
    let c = 1
if value <= 1.25:
    let d = 1
if value > 1.0:
    let e = 1
if value >= 1.25:
    let f = 1
return 0
"#).unwrap();
        for predicate in ["oeq", "une", "olt", "ole", "ogt", "oge"] {
            assert!(ir.contains(&format!("fcmp {predicate} double")), "missing {predicate}");
        }
    }

    #[test]
    fn lowers_float_comparisons_as_integer_boolean_values() {
        let ir = lower(r#"let value = 1.5
let equal = value == 1.5
let not_equal = value != 2.0
let less = value < 2.0
let less_equal = value <= 1.5
let greater = value > 1.0
let greater_equal = value >= 1.5
return equal + not_equal + less + less_equal + greater + greater_equal
"#).unwrap();
        for predicate in ["oeq", "une", "olt", "ole", "ogt", "oge"] {
            assert!(ir.contains(&format!("fcmp {predicate} double")), "missing {predicate}");
        }
        assert_eq!(ir.matches("zext i1").count(), 6);
        assert!(ir.contains("add i64"));
    }

    #[test]
    fn supports_mixed_float_integer_comparison_values() {
        let ir = lower(r#"let value = 2.5
let is_large = value > 2
return is_large
"#).unwrap();
        assert!(ir.contains("sitofp i64 2 to double"));
        assert!(ir.contains("fcmp ogt double"));
        assert!(ir.contains("zext i1"));
    }

    #[test]
    fn lowers_integer_arithmetic_and_return_to_llvm_ir() {
        let ir = lower("let answer = 6 * 7\nreturn answer\n").unwrap();
        assert!(ir.contains("mul i64 6, 7"));
        assert!(ir.contains("store i64"));
        assert!(ir.contains("load i64"));
        assert!(ir.contains("trunc i64"));
        assert!(ir.contains("ret i32"));
    }

    #[test]
    fn lowers_comparisons_as_integer_boolean_values() {
        let ir = lower("let equal = 4 == 4\nlet different = 4 != 5\nlet less = 3 < 4\nlet less_equal = 4 <= 4\nlet greater = 5 > 4\nlet greater_equal = 5 >= 5\nreturn equal + different + less + less_equal + greater + greater_equal\n").unwrap();
        assert!(ir.contains("icmp eq i64 4, 4"));
        assert!(ir.contains("icmp ne i64 4, 5"));
        assert!(ir.contains("icmp slt i64 3, 4"));
        assert!(ir.contains("icmp sle i64 4, 4"));
        assert!(ir.contains("icmp sgt i64 5, 4"));
        assert!(ir.contains("icmp sge i64 5, 5"));
        assert_eq!(ir.matches("zext i1").count(), 6);
    }

    #[test]
    fn lowers_logical_not_as_zero_test() {
        let ir = lower("let enabled = !false\nlet disabled = !true\nif !false:\n    return enabled\nreturn disabled\n").unwrap();
        assert!(ir.contains("icmp eq i64 0, 0"));
        assert!(ir.contains("icmp eq i64 1, 0"));
        assert_eq!(ir.matches("zext i1").count(), 3);
    }

    #[test]
    fn lowers_short_circuit_logical_and_and_or() {
        let and_ir = lower("let result = 0 & (1 / 0)\nreturn result\n").unwrap();
        assert!(and_ir.contains("br i1"));
        assert!(and_ir.contains("logic_rhs0:"));
        assert!(and_ir.contains("logic_short0:"));
        assert!(and_ir.contains("phi i64 [ 0, %logic_short0 ]"));
        // The potentially trapping RHS must be emitted only in the RHS block.
        assert!(and_ir.contains("call void @llvm.trap()"));

        let or_ir = lower("let result = 1 | (1 / 0)\nreturn result\n").unwrap();
        assert!(or_ir.contains("phi i64 [ 1, %logic_short0 ]"));
        assert!(or_ir.contains("logic_end0:"));
    }

    #[test]
    fn lowers_if_else_with_boolean_and_comparison_conditions() {
        let ir = lower("let value = 4\nif value > 2:\n    return 1\nelse:\n    return 0\n").unwrap();
        assert!(ir.contains("icmp sgt i64"));
        assert!(ir.contains("br i1"));
        assert!(ir.contains("if_then0:"));
        assert!(ir.contains("if_else0:"));
        assert!(!ir.contains("if_end0:"));

        let boolean_ir = lower("if true:\n    return 7\nelse:\n    return 8\n").unwrap();
        assert!(boolean_ir.contains("icmp ne i64 1, 0"));
    }

    #[test]
    fn lowers_while_loop_with_updated_condition() {
        let ir = lower("let i = 0\nwhile i < 3:\n    i = i + 1\nreturn i\n").unwrap();
        assert!(ir.contains("br label %while_cond0"));
        assert!(ir.contains("while_cond0:"));
        assert!(ir.contains("icmp slt i64"));
        assert!(ir.contains("while_body0:"));
        assert!(ir.contains("br label %while_cond0"));
        assert!(ir.contains("while_end0:"));
    }

    #[test]
    fn lowers_nested_while_loops_with_unique_labels() {
        let ir = lower("let i = 0\nwhile i < 2:\n    let j = 0\n    while j < 2:\n        j = j + 1\n    i = i + 1\nreturn i\n").unwrap();
        assert!(ir.contains("while_cond0:"));
        assert!(ir.contains("while_cond1:"));
        assert!(ir.contains("while_body0:"));
        assert!(ir.contains("while_body1:"));
        assert!(ir.contains("while_end0:"));
        assert!(ir.contains("while_end1:"));
    }

    #[test]
    fn lowers_loop_with_returning_body_and_reachable_exit() {
        let ir = lower("while true:\n    return 9\nreturn 0\n").unwrap();
        assert!(ir.contains("while_body0:"));
        assert!(ir.contains("  ret i32"));
        assert!(ir.contains("while_end0:"));
        assert!(ir.matches("ret i32").count() >= 2);
    }

    #[test]
    fn lowers_for_loop_over_literal_list() {
        let ir = lower("let total = 0\nfor item in [1, 2, 3]:\n    total = total + item\nreturn total\n").unwrap();
        assert!(ir.contains("store i64 1, ptr %slot1"));
        assert!(ir.contains("store i64 2, ptr %slot1"));
        assert!(ir.contains("store i64 3, ptr %slot1"));
        assert!(ir.contains("while_cond") == false);
        assert!(ir.matches("load i64, ptr %slot1").count() >= 3);
    }

    #[test]
    fn lowers_for_loop_over_tuple_and_restores_loop_scope() {
        let ir = lower("for item in (4, 5):\n    let doubled = item * 2\nreturn 0\n").unwrap();
        assert!(ir.contains("store i64 4, ptr %slot0"));
        assert!(ir.contains("store i64 5, ptr %slot0"));
        assert!(ir.contains("%slot2 = alloca i64"));
    }

    #[test]
    fn lowers_dynamic_range_for_loop_with_runtime_bounds() {
        let ir = lower("function sum_to(limit: Int) -> Int:\n    let total = 0\n    for item in range(limit):\n        total = total + item\n    return total\nreturn sum_to(5)\n").unwrap();
        assert!(ir.contains("range_cond"));
        assert!(ir.contains("range_body"));
        assert!(ir.contains("icmp sgt i64"));
        assert!(ir.contains("icmp slt i64"));
        assert!(ir.contains("@llvm.sadd.with.overflow.i64"));
        assert!(ir.contains("range_end"));
        assert!(ir.contains("call void @llvm.trap()"));
    }

    #[test]
    fn lowers_range_with_negative_step_and_explicit_bounds() {
        let ir = lower("for item in range(8, 0, -2):\n    let copy = item\nreturn 0\n").unwrap();
        assert!(ir.contains("store i64 8"));
        assert!(ir.contains("store i64 -2"));
        assert!(ir.contains("icmp slt i64"));
        assert!(ir.contains("icmp sgt i64"));
    }

    #[test]
    fn rejects_invalid_dynamic_range_arguments() {
        let arity = lower("for item in range():\n    let copy = item\n").unwrap_err();
        assert!(arity.message.contains("range() expects one, two, or three"));
        let float = lower("for item in range(1.5):\n    let copy = item\n").unwrap_err();
        assert!(float.message.contains("range() arguments must be integers"));
    }

    #[test]
    fn rejects_non_range_dynamic_collection_iteration() {
        let error = lower("for item in items:\n    return item\n").unwrap_err();
        assert!(error.message.contains("native collection runtime"));
    }

    #[test]
    fn lowers_user_function_parameters_return_and_call() {
        let ir = lower("function add(a: Int, b: Int) -> Int:\n    return a + b\nlet result = add(20, 22)\nreturn result\n").unwrap();
        assert!(ir.contains("define i64 @add(i64 %arg0, i64 %arg1)"));
        assert!(ir.contains("call i64 @add(i64 20, i64 22)"));
        assert!(ir.contains("ret i64"));
        assert!(ir.contains("define i32 @main()"));
    }

    #[test]
    fn lowers_zero_argument_function_and_nested_calls() {
        let ir = lower("function answer() -> Int:\n    return 42\nfunction twice(value: Int) -> Int:\n    return value * 2\nreturn twice(answer())\n").unwrap();
        assert!(ir.contains("define i64 @answer()"));
        assert!(ir.contains("call i64 @answer()"));
        assert!(ir.contains("call i64 @twice(i64"));
    }

    #[test]
    fn rejects_duplicate_function_parameters() {
        let error = lower("function bad(value: Int, value: Int) -> Int:\n    return value\n").unwrap_err();
        assert!(error.message.contains("duplicate parameter 'value'"));
    }

    #[test]
    fn lowers_float_function_parameters_returns_and_nested_calls() {
        let ir = lower("function add(a: Float, b: Float) -> Float:\n    return a + b\nfunction scale(value: Float) -> Float:\n    return add(value, 2.5) * 2.0\nlet result = scale(3)\nreturn 0\n").unwrap();
        assert!(ir.contains("define double @add(double %arg0, double %arg1)"));
        assert!(ir.contains("define double @scale(double %arg0)"));
        assert!(ir.contains("call double @add(double"));
        assert!(ir.contains("call double @scale(double"));
        assert!(ir.contains("sitofp i64 3 to double"));
        assert!(ir.contains("ret double"));
    }

    #[test]
    fn lowers_double_alias_through_shared_native_type_model() {
        let ir = lower("function scale(value: double) -> double:\n    return value * 2.0\nreturn 0\n").unwrap();
        assert!(ir.contains("define double @scale(double %arg0)"));
        assert!(ir.contains("alloca double, align 8"));
        assert!(ir.contains("store double %arg0"));
        assert!(ir.contains("fmul double"));
    }

    #[test]
    fn rejects_float_function_type_mismatches() {
        let bad_return = lower("function wrong() -> Float:\n    return 1\n").unwrap_err();
        assert!(bad_return.message.contains("Int expression cannot be returned from a Float function"));
        let bad_argument = lower("function takes_int(value: Int) -> Int:\n    return value\nreturn takes_int(1.5)\n").unwrap_err();
        assert!(bad_argument.message.contains("Float argument passed to Int parameter"));
        let bad_result = lower("function gives_float() -> Float:\n    return 1.5\nlet count = gives_float()\nreturn count\n").unwrap_err();
        assert!(bad_result.message.contains("Float expression cannot be returned from an Int function"));
    }

    #[test]
    fn rejects_unsupported_function_types_and_bad_call_arity() {
        let type_error = lower("function bad(value: String) -> Int:\n    return 0\n").unwrap_err();
        assert!(type_error.message.contains("Int/i64 and Float/f64 parameters"));
        let arity_error = lower("function one(value: Int) -> Int:\n    return value\nreturn one()\n").unwrap_err();
        assert!(arity_error.message.contains("expects 1 arguments, got 0"));
    }

    #[test]
    fn rejects_uninitialized_locals() {
        let error = lower("let value: Int\n").unwrap_err();
        assert!(error.message.contains("no initializer"));
    }

    #[test]
    fn guards_division_and_remainder_against_zero() {
        let division = lower("return 10 / 2\n").unwrap();
        assert!(division.contains("icmp eq i64 2, 0"));
        assert!(division.contains("br i1"));
        assert!(division.contains("call void @llvm.trap()"));
        assert!(division.contains("unreachable"));
        assert!(division.contains("sdiv i64 10, 2"));
        assert!(division.contains("icmp eq i64 10, -9223372036854775808"));
        assert!(division.contains("icmp eq i64 2, -1"));
        assert!(division.contains("div_overflow0:"));

        let remainder = lower("return 10 % 3\n").unwrap();
        assert!(remainder.contains("div_overflow0:"));
        assert!(remainder.contains("icmp eq i64 3, 0"));
        assert!(remainder.contains("srem i64 10, 3"));
    }

    #[test]
    fn lowers_if_with_one_returning_branch_and_scoped_locals() {
        let ir = lower("let result = 0\nif result == 0:\n    let branch_value = 5\n    result = branch_value\nresult = result + 1\nreturn result\n").unwrap();
        assert!(ir.contains("if_then0:"));
        assert!(ir.contains("if_else0:"));
        assert!(ir.contains("if_end0:"));
        assert!(ir.contains("%slot1 = alloca i64"));
        assert!(ir.contains("%slot2 = alloca i64") == false);
    }

    #[test]
    fn lowers_nested_if_blocks_with_unique_labels() {
        let ir = lower("if true:\n    if false:\n        return 1\n    else:\n        return 2\nelse:\n    return 3\n").unwrap();
        assert!(ir.contains("if_then0:"));
        assert!(ir.contains("if_then1:"));
        assert!(ir.contains("if_else1:"));
        assert!(ir.contains("if_else0:"));
    }

}
