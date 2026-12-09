use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use moshc::{lexer, parser, Interpreter, Value};

fn run(source: &str) -> Value {
    let tokens = lexer::tokenize(source).expect("Mosh source should tokenize");
    let program = parser::parse(&tokens).expect("Mosh source should parse");
    Interpreter::new().execute(&program).expect("Mosh source should execute")
}

#[test]
fn standard_string_module_exposes_consistent_string_operations() {
    assert_eq!(
        run("std.strings.upper(\"mosh\")\n"),
        Value::String("MOSH".into())
    );
    assert_eq!(
        run("std.strings.join(std.strings.split(\"a,b,c\", \",\"), \"-\")\n"),
        Value::String("a-b-c".into())
    );
    assert_eq!(
        run("std.strings.trim(\"  mosh  \")\n"),
        Value::String("mosh".into())
    );
}

#[test]
fn standard_collection_module_supports_generic_collections() {
    assert_eq!(run("std.collections.sum([2, 3, 4])\n"), Value::Integer(9));
    assert_eq!(
        run("std.collections.sorted([3, 1, 2])\n"),
        run("[1, 2, 3]\n")
    );
    assert_eq!(
        run("std.collections.reverse([1, 2, 3])\n"),
        run("[3, 2, 1]\n")
    );
    assert_eq!(
        run("std.collections.len({\"a\": 1, \"b\": 2})\n"),
        Value::Integer(2)
    );
}

#[test]
fn standard_math_and_statistics_modules_return_finite_results() {
    assert_eq!(run("std.math.abs(-7)\n"), Value::Integer(7));
    assert_eq!(run("std.math.sqrt(81)\n"), Value::Float(9.0));
    assert_eq!(
        run("std.stats.mean([2, 4, 6])\n"),
        Value::Float(4.0)
    );
    assert_eq!(
        run("std.stats.median([9, 1, 5])\n"),
        Value::Float(5.0)
    );
    assert_eq!(
        run("std.stats.variance([2, 4, 6])\n"),
        Value::Float(2.6666666666666665)
    );
    assert_eq!(
        run("std.stats.standard_deviation([2, 4, 6])\n"),
        Value::Float(2.6666666666666665_f64.sqrt())
    );
}

#[test]
fn standard_statistics_avoid_intermediate_overflow_for_large_finite_inputs() {
    let max = "1.7976931348623157e308";
    assert_eq!(run(&format!("std.stats.mean([{max}, {max}])\n")), Value::Float(f64::MAX));
    assert_eq!(run(&format!("std.stats.median([{max}, {max}])\n")), Value::Float(f64::MAX));
}

#[test]
fn standard_json_module_round_trips_nested_values() {
    let result = run(
        "let original = {\"name\": \"Mosh\", \"version\": 1, \"active\": true, \"items\": [2, 3]}\n\
         let encoded = std.json.encode(original)\n\
         let decoded = std.json.decode(encoded)\n\
         decoded[\"items\"][1]\n",
    );
    assert_eq!(result, Value::Integer(3));
    assert_eq!(
        run("std.json.decode(std.json.encode({\"ok\": true}))[\"ok\"]\n"),
        Value::Boolean(true)
    );
}

#[test]
fn standard_time_and_path_modules_have_stable_contracts() {
    assert_eq!(
        run("std.time.unix_millis() >= std.time.unix_seconds() * 1000\n"),
        Value::Boolean(true)
    );
    assert_eq!(
        run("std.paths.extension(\"src/main.mosh\")\n"),
        Value::String("mosh".into())
    );
    assert_eq!(
        run("std.paths.file_name(\"src/main.mosh\")\n"),
        Value::String("main.mosh".into())
    );
    assert_eq!(
        run("std.paths.is_absolute(\"relative/path\")\n"),
        Value::Boolean(false)
    );
}

#[test]
fn standard_file_module_reads_writes_appends_and_lists_files() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let root: PathBuf = std::env::temp_dir().join(format!(
        "mosh-stdlib-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    let file = root.join("notes.txt");
    let source = format!(
        "let dir = {:?}\n\
         let file = std.paths.join(dir, \"notes.txt\")\n\
         std.files.write_text(file, \"hello\")\n\
         std.files.append_text(file, \" mosh\")\n\
         let contents = std.files.read_text(file)\n\
         let names = std.files.list_dir(dir)\n\
         [contents, std.files.exists(file), std.files.is_file(file), std.files.file_size(file), names[0]]\n",
        root.to_string_lossy().as_ref()
    );
    let result = run(&source);
    assert_eq!(
        result,
        run("[\"hello mosh\", true, true, 10, \"notes.txt\"]\n")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn standard_file_module_creates_directories_and_reports_missing_paths() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(10_000);
    let root: PathBuf = std::env::temp_dir().join(format!(
        "mosh-stdlib-dirs-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let nested = root.join("nested").join("child");
    let source = format!(
        "let dir = {:?}\\n\\
         std.files.create_dir(dir)\\n\\
         [std.files.exists(dir), std.files.is_dir(dir), std.files.is_file(dir), std.files.list_dir({:?})]\\n",
        nested.to_string_lossy().as_ref(),
        root.to_string_lossy().as_ref()
    );
    let result = run(&source);
    assert_eq!(
        result,
        run("[true, true, false, [\\"nested\\"]]\\n")
    );

    let missing = nested.join("missing.txt");
    let source = format!("std.files.read_text({:?})\\n", missing.to_string_lossy().as_ref());
    let tokens = lexer::tokenize(&source).unwrap();
    let program = parser::parse(&tokens).unwrap();
    let error = Interpreter::new().execute(&program).unwrap_err();
    assert!(error.message.contains("cannot read text file"));

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn standard_environment_module_supports_defaults_and_executable_lookup() {
    assert_eq!(
        run("std.env.get(\"MOSH_TEST_VARIABLE_THAT_SHOULD_NOT_EXIST\", \"fallback\")\n"),
        Value::String("fallback".into())
    );
    assert!(matches!(run("std.env.current_exe()\n"), Value::String(path) if !path.is_empty()));
}

#[test]
fn standard_modules_reject_unknown_functions_and_invalid_arguments() {
    let unknown = lexer::tokenize("std.strings.not_a_function(\"x\")\n").unwrap();
    let program = parser::parse(&unknown).unwrap();
    let error = Interpreter::new().execute(&program).unwrap_err();
    assert!(error.message.contains("has no function"));

    let bad_stats = lexer::tokenize("std.stats.mean([])\n").unwrap();
    let program = parser::parse(&bad_stats).unwrap();
    let error = Interpreter::new().execute(&program).unwrap_err();
    assert!(error.message.contains("must not be empty"));
}
