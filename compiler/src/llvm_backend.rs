//! First LLVM IR backend for the integer-only, straight-line Mosh subset.
//!
//! This deliberately rejects unsupported AST nodes instead of silently compiling
//! them with different semantics. The interpreter remains the complete runtime.

use crate::lexer::TokenKind;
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

#[derive(Default)]
struct FunctionEmitter {
    body: String,
    variables: HashMap<String, String>,
    next_value: usize,
    next_guard: usize,
    terminated: bool,
}

impl FunctionEmitter {
    fn temporary(&mut self) -> String {
        let name = format!("%v{}", self.next_value);
        self.next_value += 1;
        name
    }

    fn emit_expr(&mut self, expr: &Expr) -> Result<String, CodegenError> {
        match expr {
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
            Expr::Binary { left, operator, right, .. } => {
                let left = self.emit_expr(left)?;
                let right = self.emit_expr(right)?;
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
                    writeln!(self.body, "  br i1 {is_zero}, label %div_zero{guard}, label %div_ok{guard}").unwrap();
                    writeln!(self.body, "div_zero{guard}:").unwrap();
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

    fn emit_statement(&mut self, stmt: &Stmt) -> Result<(), CodegenError> {
        if self.terminated {
            return Err(CodegenError {
                message: "statement appears after an unconditional return".into(),
            });
        }
        match stmt {
            Stmt::Let { name, value: Some(value), .. } => {
                if self.variables.contains_key(name) {
                    return Err(CodegenError { message: format!("duplicate local '{name}'") });
                }
                let value = self.emit_expr(value)?;
                let slot = format!("%slot{}", self.variables.len());
                writeln!(self.body, "  {slot} = alloca i64, align 8").unwrap();
                writeln!(self.body, "  store i64 {value}, ptr {slot}, align 8").unwrap();
                self.variables.insert(name.clone(), slot);
                Ok(())
            }
            Stmt::Let { name, value: None, .. } => Err(CodegenError {
                message: format!("local '{name}' has no initializer"),
            }),
            Stmt::Assign { target: Expr::Identifier { name, .. }, value, .. } => {
                let slot = self.variables.get(name).cloned().ok_or_else(|| CodegenError {
                    message: format!("assignment to unknown local '{name}'"),
                })?;
                let value = self.emit_expr(value)?;
                writeln!(self.body, "  store i64 {value}, ptr {slot}, align 8").unwrap();
                Ok(())
            }
            Stmt::Expression { expression, .. } => {
                let _ = self.emit_expr(expression)?;
                Ok(())
            }
            Stmt::Return { value: Some(value), .. } => {
                let value = self.emit_expr(value)?;
                let narrowed = self.temporary();
                writeln!(self.body, "  {narrowed} = trunc i64 {value} to i32").unwrap();
                writeln!(self.body, "  ret i32 {narrowed}").unwrap();
                self.terminated = true;
                Ok(())
            }
            Stmt::Return { value: None, .. } => {
                self.body.push_str("  ret i32 0\n");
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
/// Supported for this first backend slice: initialized integer locals, integer
/// assignments, + - * / %, unary minus, expression statements, and return.
/// Control flow, functions, collections, strings, device APIs and unsafe memory
/// operations are rejected until their lowering and runtime ABI are implemented.
pub fn emit_module(program: &Program) -> Result<String, CodegenError> {
    let mut function = FunctionEmitter::default();
    for statement in &program.statements {
        function.emit_statement(statement)?;
    }
    if !function.terminated {
        function.body.push_str("  ret i32 0\n");
    }

    let mut ir = String::from(
        "; Generated by Mosh. LLVM IR uses opaque pointers (LLVM 15+).\n\
         source_filename = \"mosh_module\"\n\n\
         declare void @llvm.trap()\n\n\
         define i32 @main() {\nentry:\n",
    );
    ir.push_str(&function.body);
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
    fn lowers_integer_arithmetic_and_return_to_llvm_ir() {
        let ir = lower("let answer = 6 * 7\nreturn answer\n").unwrap();
        assert!(ir.contains("mul i64 6, 7"));
        assert!(ir.contains("store i64"));
        assert!(ir.contains("load i64"));
        assert!(ir.contains("trunc i64"));
        assert!(ir.contains("ret i32"));
    }

    #[test]
    fn rejects_control_flow_instead_of_emitting_wrong_code() {
        let error = lower("if true:\n    return 1\n").unwrap_err();
        assert!(error.message.contains("not supported"));
    }

    #[test]
    fn rejects_uninitialized_locals() {
        let error = lower("let value\n").unwrap_err();
        assert!(error.message.contains("no initializer"));
    }

    #[test]
    fn guards_division_and_remainder_against_zero() {
        let division = lower("return 10 / 2\\n").unwrap();
        assert!(division.contains("icmp eq i64 2, 0"));
        assert!(division.contains("br i1"));
        assert!(division.contains("call void @llvm.trap()"));
        assert!(division.contains("unreachable"));
        assert!(division.contains("sdiv i64 10, 2"));

        let remainder = lower("return 10 % 3\\n").unwrap();
        assert!(remainder.contains("icmp eq i64 3, 0"));
        assert!(remainder.contains("srem i64 10, 3"));
    }
}
