//! LLVM IR backend for the initial integer and conditional-control-flow subset.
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
    next_slot: usize,
    next_guard: usize,
    next_block: usize,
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

    fn emit_condition(&mut self, expr: &Expr) -> Result<String, CodegenError> {
        if let Expr::Binary { left, operator, right, .. } = expr {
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
                self.terminated = then_terminated && else_terminated;
                if !self.terminated {
                    writeln!(self.body, "if_end{block}:").unwrap();
                }
                Ok(())
            }
            Stmt::For { name, iterable, body, .. } => {
                let elements = match iterable {
                    Expr::List { elements, .. } | Expr::Tuple { elements, .. } => elements,
                    _ => return Err(CodegenError {
                        message: "LLVM backend currently supports for-loops only over literal lists and tuples; dynamic iteration is not implemented".into(),
                    }),
                };
                if self.variables.contains_key(name) {
                    return Err(CodegenError {
                        message: format!("for-loop variable '{name}' shadows an existing local, which the initial LLVM backend does not support"),
                    });
                }
                let outer_variables = self.variables.clone();
                let slot = format!("%slot{}", self.next_slot);
                self.next_slot += 1;
                writeln!(self.body, "  {slot} = alloca i64, align 8").unwrap();
                self.variables.insert(name.clone(), slot.clone());

                for element in elements {
                    if self.terminated {
                        break;
                    }
                    self.variables = outer_variables.clone();
                    self.variables.insert(name.clone(), slot.clone());
                    let value = self.emit_expr(element)?;
                    writeln!(self.body, "  store i64 {value}, ptr {slot}, align 8").unwrap();
                    self.terminated = false;
                    for statement in body {
                        self.emit_statement(statement)?;
                    }
                }

                self.variables = outer_variables;
                Ok(())
            }
            Stmt::While { condition, body, .. } => {
                let block = self.next_block;
                self.next_block += 1;
                let outer_variables = self.variables.clone();

                writeln!(self.body, "  br label %while_cond{block}").unwrap();
                writeln!(self.body, "while_cond{block}:").unwrap();
                let condition = self.emit_condition(condition)?;
                writeln!(self.body, "  br i1 {condition}, label %while_body{block}, label %while_end{block}").unwrap();

                writeln!(self.body, "while_body{block}:").unwrap();
                self.variables = outer_variables.clone();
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
                self.terminated = false;
                writeln!(self.body, "while_end{block}:").unwrap();
                Ok(())
            }
            Stmt::Let { name, value: Some(value), .. } => {
                if self.variables.contains_key(name) {
                    return Err(CodegenError { message: format!("duplicate local '{name}'") });
                }
                let value = self.emit_expr(value)?;
                let slot = format!("%slot{}", self.next_slot);
                self.next_slot += 1;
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
/// Supported subset: initialized integer locals, assignments, arithmetic, boolean
/// and comparison conditions, if/else, while loops, and statically unrolled for-loops
/// over literal integer lists/tuples. Dynamic iteration, functions, strings, device
/// APIs and unsafe memory operations remain unsupported until their lowering and
/// runtime ABI are implemented.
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
        assert!(ir.contains("ret i32 0"));
    }

    #[test]
    fn lowers_for_loop_over_literal_list() {
        let ir = lower("let total = 0\\nfor item in [1, 2, 3]:\\n    total = total + item\\nreturn total\\n").unwrap();
        assert!(ir.contains("store i64 1, ptr %slot1"));
        assert!(ir.contains("store i64 2, ptr %slot1"));
        assert!(ir.contains("store i64 3, ptr %slot1"));
        assert!(ir.contains("while_cond") == false);
        assert!(ir.matches("load i64, ptr %slot1").count() >= 3);
    }

    #[test]
    fn lowers_for_loop_over_tuple_and_restores_loop_scope() {
        let ir = lower("for item in (4, 5):\\n    let doubled = item * 2\\nreturn 0\\n").unwrap();
        assert!(ir.contains("store i64 4, ptr %slot0"));
        assert!(ir.contains("store i64 5, ptr %slot0"));
        assert!(ir.contains("%slot2 = alloca i64"));
    }

    #[test]
    fn rejects_dynamic_for_loop_iteration() {
        let error = lower("for item in items:\\n    return item\\n").unwrap_err();
        assert!(error.message.contains("dynamic iteration is not implemented"));
    }

    #[test]
    fn rejects_uninitialized_locals() {
        let error = lower("let value\n").unwrap_err();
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

        let remainder = lower("return 10 % 3\n").unwrap();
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
