use std::io::Write;
use std::process::{Command, Stdio};

fn run_mosh(args: &[&str], input: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mosh"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start Mosh CLI");
    child
        .stdin
        .take()
        .expect("Mosh stdin")
        .write_all(input.as_bytes())
        .expect("write Mosh input");
    child.wait_with_output().expect("wait for Mosh CLI")
}

#[test]
fn short_course_flag_runs_first_lesson_and_can_pause() {
    let output = run_mosh(&["-c", "."], "q\n");
    assert!(output.status.success(), "course exited with {}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.is_empty(), "unexpected course error: {stderr}");
    assert!(stdout.contains("Mosh interactive course"), "missing course header: {stdout}");
    assert!(stdout.contains("1. Values, variables, and arithmetic"), "missing first lesson: {stdout}");
    assert!(stdout.contains("42"), "first lesson example did not execute: {stdout}");
    assert!(stdout.contains("Course paused"), "q should pause the course: {stdout}");
}

#[test]
fn course_rejects_a_file_as_its_workspace() {
    let output = run_mosh(&["course", "Cargo.toml"], "");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("course workspace is not a directory"), "unexpected diagnostic: {stderr}");
}

#[test]
fn command_help_describes_the_course_shortcut() {
    let output = run_mosh(&["help", "-c"], "");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("mosh -c [directory]"), "missing course command help: {stdout}");
}
