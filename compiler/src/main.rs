use moshc::{interpreter, lexer, llvm_backend, parser, semantic, typecheck};

use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!("Mosh {VERSION} — interpreted programming language");
    println!();
    println!("USAGE:");
    println!("    mosh [repl]");
    println!("    mosh run <source.mosh>");
    println!("    mosh check <source.mosh>");
    println!("    mosh test <test.mosh>");
    println!("    mosh compile-ir <source.mosh> [output.ll]");
    println!("    mosh compile <source.mosh> [output]");
    println!("    mosh lex <source.mosh>");
    println!("    mosh parse <source.mosh>");
    println!("    mosh --version");
    println!();
    println!("Mosh runs source files directly in its interpreter.");
    println!("compile-ir emits LLVM IR for the initial integer subset.");
    println!("compile invokes clang to produce a native executable.");
    println!("Unsupported language constructs are rejected by this experimental backend.");
    println!("The check command runs semantic and type diagnostics.");
    println!("The test command runs a Mosh test file; use assert() for checks.");
}

fn read_source(path: &str) -> Result<String, ExitCode> {
    fs::read_to_string(path).map_err(|error| {
        eprintln!("mosh: cannot read '{path}': {error}");
        ExitCode::from(1)
    })
}

fn parse_program(path: &str, tokens: &[lexer::Token]) -> Option<parser::Program> {
    match parser::parse_recovering(tokens) {
        Ok(output) if output.errors.is_empty() => Some(output.program),
        Ok(output) => {
            for error in output.errors { eprintln!("mosh: {path}: {error}"); }
            None
        }
        Err(error) => { eprintln!("mosh: {path}: {error}"); None }
    }
}

fn parse_source(path: &str, source: &str) -> Option<parser::Program> {
    let tokens = match lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => { eprintln!("mosh: {path}: {error}"); return None; }
    };
    parse_program(path, &tokens)
}


fn checked_llvm_ir(path: &str) -> Result<String, ExitCode> {
    if !path.ends_with(".mosh") {
        eprintln!("mosh: expected a .mosh source file");
        return Err(ExitCode::from(2));
    }
    let source = read_source(path)?;
    let program = parse_source(path, &source).ok_or_else(|| ExitCode::from(1))?;
    if let Err(errors) = semantic::analyze(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return Err(ExitCode::from(1));
    }
    if let Err(errors) = typecheck::check(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return Err(ExitCode::from(1));
    }
    llvm_backend::emit_module(&program).map_err(|error| {
        eprintln!("mosh: {path}: LLVM code generation failed: {error}");
        ExitCode::from(1)
    })
}

fn compile_output_path(source: &str, requested: Option<String>, extension: &str) -> PathBuf {
    requested.map(PathBuf::from).unwrap_or_else(|| Path::new(source).with_extension(extension))
}

fn run_compile_ir(path: &str, requested_output: Option<String>) -> ExitCode {
    let ir = match checked_llvm_ir(path) { Ok(ir) => ir, Err(code) => return code };
    let output = compile_output_path(path, requested_output, "ll");
    match fs::write(&output, ir) {
        Ok(()) => { println!("LLVM IR written to {}", output.display()); ExitCode::SUCCESS }
        Err(error) => { eprintln!("mosh: cannot write '{}': {error}", output.display()); ExitCode::from(1) }
    }
}

fn run_compile(path: &str, requested_output: Option<String>) -> ExitCode {
    let ir = match checked_llvm_ir(path) { Ok(ir) => ir, Err(code) => return code };
    let output = compile_output_path(path, requested_output, if cfg!(windows) { "exe" } else { "out" });
    let ir_path = output.with_extension("ll");
    if let Err(error) = fs::write(&ir_path, ir) {
        eprintln!("mosh: cannot write '{}': {error}", ir_path.display());
        return ExitCode::from(1);
    }
    let result = Command::new("clang")
        .arg("-x").arg("ir").arg(&ir_path).arg("-O0").arg("-o").arg(&output)
        .status();
    let _ = fs::remove_file(&ir_path);
    match result {
        Ok(status) if status.success() => {
            println!("Native executable written to {}", output.display());
            ExitCode::SUCCESS
        }
        Ok(status) => {
            eprintln!("mosh: clang failed with status {status}");
            ExitCode::from(status.code().unwrap_or(1).clamp(1, 255) as u8)
        }
        Err(error) => {
            eprintln!("mosh: cannot start clang: {error}. Install LLVM/Clang and ensure 'clang' is on PATH.");
            ExitCode::from(1)
        }
    }
}

fn run_file(path: &str) -> ExitCode {
    if !path.ends_with(".mosh") {
        eprintln!("mosh: expected a .mosh source file");
        return ExitCode::from(2);
    }
    let source = match read_source(path) { Ok(s) => s, Err(code) => return code };
    let Some(program) = parse_source(path, &source) else { return ExitCode::from(1); };
    if let Err(errors) = semantic::analyze(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return ExitCode::from(1);
    }
    if let Err(errors) = typecheck::check(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return ExitCode::from(1);
    }
    let mut interpreter = interpreter::Interpreter::new();
    interpreter.set_source_path(path);
    match interpreter.execute(&program) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => { eprintln!("mosh: {path}: runtime error: {error}"); ExitCode::from(1) }
    }
}

fn run_test_file(path: &str) -> ExitCode {
    let result = run_file(path);
    if result == ExitCode::SUCCESS {
        println!("test result: PASS ({path})");
    }
    result
}

fn run_repl() -> ExitCode {
    println!("Mosh {VERSION} interactive interpreter");
    println!("Type :help for commands; :quit or :q to exit.");
    let stdin = io::stdin();
    let mut interpreter = interpreter::Interpreter::new();
    interpreter.set_echo(true);
    let mut line = String::new();

    loop {
        print!(">>> ");
        if io::stdout().flush().is_err() { return ExitCode::from(1); }
        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => { eprintln!("mosh: input error: {error}"); return ExitCode::from(1); }
        }

        let first = line.trim_end_matches(['\r', '\n']);
        if first == ":quit" || first == ":q" { break; }
        if first == ":help" {
            println!("Enter Mosh expressions or statements.");
            println!("For if/else, while, for, and function blocks, finish with a blank line.");
            println!("Commands: :help, :quit, :q");
            continue;
        }
        if first.trim().is_empty() { continue; }

        let mut source = first.to_owned();
        if first.trim_end().ends_with(':') {
            loop {
                print!("... ");
                if io::stdout().flush().is_err() { return ExitCode::from(1); }
                line.clear();
                match stdin.lock().read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) => { eprintln!("mosh: input error: {error}"); return ExitCode::from(1); }
                }
                let continuation = line.trim_end_matches(['\r', '\n']);
                if continuation.trim().is_empty() { break; }
                source.push('\n');
                source.push_str(continuation);
            }
        }

        let Some(program) = parse_source("<repl>", &source) else { continue; };
        match interpreter.execute(&program) {
            Ok(_) => {}
            Err(error) => eprintln!("mosh: runtime error: {error}"),
        }
    }
    println!("Goodbye.");
    ExitCode::SUCCESS
}

fn run_lexer(path: &str) -> ExitCode {
    let source = match read_source(path) { Ok(s) => s, Err(code) => return code };
    match lexer::tokenize(&source) {
        Ok(tokens) => {
            for token in tokens {
                println!("{:?} {:?} {}:{}-{}:{}", token.kind, token.lexeme,
                    token.span.line, token.span.column, token.span.end_line, token.span.end_column);
            }
            ExitCode::SUCCESS
        }
        Err(error) => { eprintln!("mosh: {path}: {error}"); ExitCode::from(1) }
    }
}

fn run_parser(path: &str) -> ExitCode {
    let source = match read_source(path) { Ok(s) => s, Err(code) => return code };
    match parse_source(path, &source) {
        Some(program) => { println!("{program:#?}"); ExitCode::SUCCESS }
        None => ExitCode::from(1),
    }
}

fn run_checker(path: &str) -> ExitCode {
    let source = match read_source(path) { Ok(s) => s, Err(code) => return code };
    let Some(program) = parse_source(path, &source) else { return ExitCode::from(1); };
    if let Err(errors) = semantic::analyze(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return ExitCode::from(1);
    }
    match typecheck::check(&program) {
        Ok(()) => { println!("{path}: semantic and type checks passed"); ExitCode::SUCCESS }
        Err(errors) => {
            for error in errors { eprintln!("mosh: {path}: {error}"); }
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("--help") | Some("-h") => { print_help(); ExitCode::SUCCESS }
        Some("--version") | Some("-V") => { println!("mosh {VERSION}"); ExitCode::SUCCESS }
        Some("run") => match args.next() {
            Some(path) => run_file(&path),
            None => { eprintln!("mosh: 'run' requires a .mosh file"); ExitCode::from(2) }
        },
        Some("compile-ir") => match args.next() {
            Some(path) => run_compile_ir(&path, args.next()),
            None => { eprintln!("compile-ir requires a .mosh file"); ExitCode::from(2) }
        },
        Some("compile") => match args.next() {
            Some(path) => run_compile(&path, args.next()),
            None => { eprintln!("compile requires a .mosh file"); ExitCode::from(2) }
        },
        Some("repl") => run_repl(),
        Some("lex") => match args.next() {
            Some(path) => run_lexer(&path),
            None => { eprintln!("mosh: 'lex' requires a source file"); ExitCode::from(2) }
        },
        Some("parse") => match args.next() {
            Some(path) => run_parser(&path),
            None => { eprintln!("mosh: 'parse' requires a source file"); ExitCode::from(2) }
        },
        Some("check") => match args.next() {
            Some(path) => run_checker(&path),
            None => { eprintln!("mosh: 'check' requires a source file"); ExitCode::from(2) }
        },
        Some("test") => match args.next() {
            Some(path) => run_test_file(&path),
            None => { eprintln!("mosh: 'test' requires a .mosh test file"); ExitCode::from(2) }
        },
        Some(other) => {
            eprintln!("mosh: unsupported command or argument: {other}");
            eprintln!("Run 'mosh --help' for usage.");
            ExitCode::from(2)
        }
        None => run_repl(),
    }
}
