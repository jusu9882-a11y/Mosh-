use std::io::Write;
use std::process::{Command, Stdio};

fn run_repl(input: &str) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mosh"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Mosh REPL");
    child
        .stdin
        .take()
        .expect("REPL stdin")
        .write_all(input.as_bytes())
        .expect("write REPL input");
    let output = child.wait_with_output().expect("wait for REPL");
    assert!(output.status.success(), "REPL exited with {}", output.status);
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn repl_keeps_bindings_between_submissions() {
    let (stdout, stderr) = run_repl("mut total = 40\ntotal = total + 2\ntotal\n:quit\n");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(stdout.contains("42"), "expected persistent result: {stdout}");
}

#[test]
fn repl_collects_multiline_parenthesized_expressions() {
    let (stdout, stderr) = run_repl("print(\n    20 +\n    22\n)\n:quit\n");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(stdout.contains("42"), "expected multiline result: {stdout}");
}

#[test]
fn repl_collects_function_blocks_and_runs_them() {
    let (stdout, stderr) = run_repl(
        "function double(value: Int) -> Int:\n    return value * 2\n\ndouble(21)\n:quit\n",
    );
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(stdout.contains("42"), "expected function result: {stdout}");
}

#[test]
fn repl_recovers_after_static_type_error() {
    let (stdout, stderr) = run_repl(
        "let broken: Int = \"wrong\"\nlet answer = 42\nanswer\n:quit\n",
    );
    assert!(stderr.contains("type error"), "expected type diagnostic: {stderr}");
    assert!(stdout.contains("42"), "REPL should continue after error: {stdout}");
}

#[test]
fn repl_ignores_brackets_inside_comments_when_collecting_groups() {
    let (stdout, stderr) = run_repl(
        "print(\\n    20 + @ ) this bracket is only a comment\\n    22\\n)\\n:quit\\n",
    );
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(stdout.contains("42"), "expected grouped expression result: {stdout}");
}

#[test]
fn repl_does_not_wait_for_identifiers_ending_in_boolean_keywords() {
    let (stdout, stderr) = run_repl("let brand = 42\\nbrand\\n:quit\\n");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(stdout.contains("42"), "expected immediate identifier result: {stdout}");
}
