use moshc::{interpreter, lexer, llvm, mir, parser, semantic, typecheck};

use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::process::{Command, ExitCode};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!("Mosh {VERSION} — interpreted programming language");
    println!();
    println!("USAGE:");
    println!("    mosh [repl]");
    println!("    mosh run <source.mosh>");
    println!("    mosh build <source.mosh> [-o output]");
    println!("    mosh check <source.mosh>");
    println!("    mosh test <test.mosh>");
    println!("    mosh lex <source.mosh>");
    println!("    mosh parse <source.mosh>");
    println!("    mosh course [directory]");
    println!("    mosh -c [directory]       Start the interactive Mosh course");
    println!("    mosh help <command>");
    println!("    mosh --version");
    println!();
    println!("Mosh runs source files in its interpreter or builds supported programs to native executables.");
    println!("The check command runs semantic and type diagnostics.");
    println!("The test command runs a Mosh test file; use assert() for checks.");
    println!("The course command teaches Mosh step by step and runs examples.");
    println!("Use 'mosh -c .' to start the course in the current directory.");
}


fn run_course(workspace: Option<&str>) -> ExitCode {
    let directory = workspace.unwrap_or(".");
    match fs::metadata(directory) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            eprintln!("mosh: course workspace is not a directory: {directory}");
            return ExitCode::from(2);
        }
        Err(error) => {
            eprintln!("mosh: cannot open course workspace '{directory}': {error}");
            return ExitCode::from(1);
        }
    }

    println!("Mosh interactive course");
    println!("Workspace: {}", fs::canonicalize(directory)
        .unwrap_or_else(|_| directory.into()).display());
    println!("Learn the language with short lessons and runnable examples.");
    println!("Press Enter for the next lesson, or type q then Enter to quit.");

    let lessons: [(&str, &str, &str); 4] = [
        (
            "1. Values, variables, and arithmetic",
            "Use let for an immutable binding and mut for a value you want to change.",
            r#"let answer = 6 * 7
print(answer)"#,
        ),
        (
            "2. Conditions",
            "An if statement runs its indented body when its condition is true.",
            r#"if 10 > 3:
    print("Conditions work")"#,
        ),
        (
            "3. Loops",
            "range(1, 6) produces the numbers 1 through 5. A for loop visits each value.",
            r#"mut total = 0
for number in range(1, 6):
    total = total + number
print(total)"#,
        ),
        (
            "4. Functions",
            "Functions group reusable instructions and can return a result.",
            r#"function double(value):
    return value * 2
print(double(21))"#,
        ),
    ];

    let stdin = io::stdin();
    let mut input = String::new();
    for (title, explanation, source) in lessons {
        println!("\n{title}\n{explanation}\nExample:");
        println!("{source}");
        let Some(program) = parse_source("<course example>", source) else {
            return ExitCode::from(1);
        };
        if let Err(errors) = semantic::analyze(&program) {
            for error in errors { eprintln!("mosh: course example: {error}"); }
            return ExitCode::from(1);
        }
        if let Err(errors) = typecheck::check(&program) {
            for error in errors { eprintln!("mosh: course example: {error}"); }
            return ExitCode::from(1);
        }
        let mut runtime = interpreter::Interpreter::new();
        if let Err(error) = runtime.execute(&program) {
            eprintln!("mosh: course example runtime error: {error}");
            return ExitCode::from(1);
        }
        print!("Press Enter to continue (q to quit): ");
        if io::stdout().flush().is_err() { return ExitCode::from(1); }
        input.clear();
        match stdin.lock().read_line(&mut input) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(_) if input.trim().eq_ignore_ascii_case("q") => {
                println!("Course paused. Run 'mosh -c .' to start again.");
                return ExitCode::SUCCESS;
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("mosh: course input error: {error}");
                return ExitCode::from(1);
            }
        }
    }
    println!("\nCourse introduction complete. Try 'mosh --help' or create your own .mosh file.");
    ExitCode::SUCCESS
}

fn print_command_help(command: &str) {
    match command {
        "run" => println!("mosh run <file.mosh>  Execute a Mosh source file."),
        "build" => println!("mosh build <file.mosh> [-o output]  Compile a supported program with LLVM and clang."),
        "repl" => println!("mosh repl             Start the interactive interpreter."),
        "check" => println!("mosh check <file.mosh>  Parse, analyze, and type-check a file."),
        "test" => println!("mosh test <file.mosh>  Run a test file; use assert() for checks."),
        "course" | "-c" => println!("mosh -c [directory]   Start the interactive Mosh course."),
        "lex" => println!("mosh lex <file.mosh>   Print lexer tokens."),
        "parse" => println!("mosh parse <file.mosh>  Print the parsed syntax tree."),
        _ => {
            eprintln!("mosh: no help available for '{command}'");
            println!("Run 'mosh --help' to see all commands.");
        }
    }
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

fn run_native_build(path: &str, output: Option<&str>) -> ExitCode {
    if !path.ends_with(".mosh") {
        eprintln!("mosh: build expects a .mosh source file");
        return ExitCode::from(2);
    }
    let source = match read_source(path) {
        Ok(source) => source,
        Err(code) => return code,
    };
    let Some(program) = parse_source(path, &source) else {
        return ExitCode::from(1);
    };
    if let Err(errors) = semantic::analyze(&program) {
        for error in errors { eprintln!("mosh: {path}: {error}"); }
        return ExitCode::from(1);
    }
    let ownership = match typecheck::check_with_ownership(&program) {
        Ok(plan) => plan,
        Err(errors) => {
            for error in errors { eprintln!("mosh: {path}: {error}"); }
            return ExitCode::from(1);
        }
    };
    let module = match mir::lower_with_ownership(&program, &ownership) {
        Ok(module) => module,
        Err(errors) => {
            for error in errors { eprintln!("mosh: {path}: {error}"); }
            return ExitCode::from(1);
        }
    };
    let ir = match llvm::generate(&module) {
        Ok(ir) => ir,
        Err(errors) => {
            for error in errors { eprintln!("mosh: {path}: {error}"); }
            return ExitCode::from(1);
        }
    };

    let output_path = output.map(std::path::PathBuf::from).unwrap_or_else(|| {
        let mut path = std::path::PathBuf::from(path);
        path.set_extension(if cfg!(windows) { "exe" } else { "" });
        path
    });
    let ir_path = env::temp_dir().join(format!("mosh-build-{}.ll", std::process::id()));
    if let Err(error) = fs::write(&ir_path, ir) {
        eprintln!("mosh: cannot write temporary LLVM IR: {error}");
        return ExitCode::from(1);
    }
    let result = Command::new("clang")
        .arg("-x").arg("ir")
        .arg("-O0")
        .arg(&ir_path)
        .arg("-o").arg(&output_path)
        .output();
    let _ = fs::remove_file(&ir_path);
    match result {
        Ok(result) if result.status.success() => {
            println!("Built native executable: {}", output_path.display());
            ExitCode::SUCCESS
        }
        Ok(result) => {
            eprintln!("mosh: clang failed to build '{path}':");
            eprint!("{}", String::from_utf8_lossy(&result.stderr));
            ExitCode::from(1)
        }
        Err(error) => {
            eprintln!("mosh: cannot run clang: {error}");
            eprintln!("Install LLVM/Clang and ensure 'clang' is on PATH.");
            ExitCode::from(1)
        }
    }
}

fn run_test_file(path: &str) -> ExitCode {
    let result = run_file(path);
    if result == ExitCode::SUCCESS {
        println!("test result: PASS ({path})");
    }
    result
}

fn repl_needs_continuation(source: &str) -> bool {
    let mut round = 0_i32;
    let mut square = 0_i32;
    let mut curly = 0_i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_comment = false;
    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '@' => in_comment = true,
            '"' => in_string = true,
            '(' => round += 1,
            ')' => round -= 1,
            '[' => square += 1,
            ']' => square -= 1,
            '{' => curly += 1,
            '}' => curly -= 1,
            _ => {}
        }
    }
    if in_string || round > 0 || square > 0 || curly > 0 {
        return true;
    }
    let trimmed = source.trim_end();
    if trimmed.ends_with([':', ',', '+', '-', '*', '/', '=']) {
        return true;
    }
    let last_word = trimmed
        .rsplit(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .next()
        .unwrap_or("");
    matches!(last_word, "and" | "or")
}

fn run_repl() -> ExitCode {
    println!("Mosh {VERSION} interactive interpreter");
    println!("Type :help for commands; :quit or :q to exit.");
    let stdin = io::stdin();
    let mut interpreter = interpreter::Interpreter::new();
    interpreter.set_echo(true);
    let mut line = String::new();
    // Retain accepted source for static analysis of names declared at earlier prompts.
    // Execute only the new submission so previous side effects are never replayed.
    let mut accepted_source = String::new();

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
            println!("Each submission is parsed, semantically analyzed, and type-checked.");
            println!("Commands: :help, :quit, :q");
            continue;
        }
        if first.trim().is_empty() { continue; }

        let mut source = first.to_owned();
        let mut block_mode = first.trim_end().ends_with(':');
        while block_mode || repl_needs_continuation(&source) {
            print!("... ");
            if io::stdout().flush().is_err() { return ExitCode::from(1); }
            line.clear();
            match stdin.lock().read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) => { eprintln!("mosh: input error: {error}"); return ExitCode::from(1); }
            }
            let continuation = line.trim_end_matches(['\r', '\n']);
            if continuation.trim().is_empty() {
                if block_mode { break; }
                continue;
            }
            source.push('\n');
            source.push_str(continuation);
            block_mode = block_mode || continuation.trim_end().ends_with(':');
        }

        // The file parser treats physical newlines as statement boundaries. In the
        // REPL, fold newlines inside grouped expressions into spaces before parsing.
        let source = repl_fold_grouped_newlines(&source);
        let Some(program) = parse_source("<repl>", &source) else { continue; };
        let mut candidate_source = accepted_source.clone();
        candidate_source.push_str(&source);
        candidate_source.push('\n');
        let Some(candidate_program) = parse_source("<repl history>", &candidate_source) else {
            continue;
        };
        if let Err(errors) = semantic::analyze(&candidate_program) {
            for error in errors { eprintln!("mosh: semantic error: {error}"); }
            continue;
        }
        if let Err(errors) = typecheck::check(&candidate_program) {
            for error in errors { eprintln!("mosh: type error: {error}"); }
            continue;
        }

        // A runtime error can occur after earlier statements have had side effects.
        accepted_source = candidate_source;
        match interpreter.execute(&program) {
            Ok(_) => {}
            Err(error) => eprintln!("mosh: runtime error: {error}"),
        }
    }
    println!("Goodbye.");
    ExitCode::SUCCESS
}

fn repl_fold_grouped_newlines(source: &str) -> String {
    let mut folded = String::with_capacity(source.len());
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;

    let mut characters = source.chars().peekable();
    while let Some(character) = characters.next() {
        if comment {
            folded.push(character);
            if character == '\n' {
                comment = false;
            }
            continue;
        }
        if let Some(delimiter) = quote {
            folded.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == delimiter {
                quote = None;
            }
            continue;
        }
        match character {
            '"' => {
                quote = Some(character);
                folded.push(character);
            }
            '@' if depth > 0 => {
                // A comment inside a grouped expression must not leave a
                // physical newline token for the parser. Remove the comment
                // and fold its terminating newline into the surrounding group.
                for next in characters.by_ref() {
                    if next == '\n' {
                        folded.push(' ');
                        break;
                    }
                }
            }
            '@' => {
                comment = true;
                folded.push(character);
            }
            '(' | '[' | '{' => {
                depth += 1;
                folded.push(character);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                folded.push(character);
            }
            '\n' if depth > 0 => folded.push(' '),
            _ => folded.push(character),
        }
    }
    folded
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
        Some("build") => {
            let path = match args.next() {
                Some(path) => path,
                None => {
                    eprintln!("mosh: 'build' requires a .mosh source file");
                    return ExitCode::from(2);
                }
            };
            let mut output = None;
            while let Some(argument) = args.next() {
                if argument == "-o" || argument == "--output" {
                    output = args.next();
                    if output.is_none() {
                        eprintln!("mosh: {argument} requires a path");
                        return ExitCode::from(2);
                    }
                } else {
                    eprintln!("mosh: unexpected build argument: {argument}");
                    return ExitCode::from(2);
                }
            }
            run_native_build(&path, output.as_deref())
        },
        Some("run") => match args.next() {
            Some(path) => run_file(&path),
            None => { eprintln!("mosh: 'run' requires a .mosh file"); ExitCode::from(2) }
        },
        Some("repl") => run_repl(),
        Some("-c") | Some("course") => {
            let workspace = args.next();
            run_course(workspace.as_deref())
        }
        Some("help") => match args.next() {
            Some(command) => { print_command_help(&command); ExitCode::SUCCESS }
            None => { print_help(); ExitCode::SUCCESS }
        },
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
