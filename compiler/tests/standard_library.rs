use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use moshc::{lexer, parser, Interpreter, Value};

fn run(source: &str) -> Value {
    let tokens = lexer::tokenize(source).expect("Mosh source should tokenize");
    let program = parser::parse(&tokens).expect("Mosh source should parse");
    Interpreter::new().execute(&program).expect("Mosh source should execute")
}

fn run_with_root(source: &str, root: &std::path::Path) -> Value {
    let tokens = lexer::tokenize(source).expect("Mosh source should tokenize");
    let program = parser::parse(&tokens).expect("Mosh source should parse");
    Interpreter::with_fs_root(root).expect("filesystem sandbox should open")
        .execute(&program).expect("Mosh source should execute")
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
    let source =
        "let file = \"notes.txt\"\n\
         std.files.write_text(file, \"hello\")\n\
         std.files.append_text(file, \" mosh\")\n\
         let contents = std.files.read_text(file)\n\
         let names = std.files.list_dir(\".\")\n\
         [contents, std.files.exists(file), std.files.is_file(file), std.files.file_size(file), names[0]]\n";
    let result = run_with_root(source, &root);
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
    fs::create_dir_all(&root).unwrap();
    let nested = root.join("nested").join("child");
    let source =
        "let dir = \"nested/child\"\nstd.files.create_dir(dir)\n[std.files.exists(dir), std.files.is_dir(dir), std.files.is_file(dir), std.files.list_dir(\".\")]\n";
    let result = run_with_root(source, &root);
    assert_eq!(
        result,
        run("[true, true, false, [\"nested\"]]\n")
    );

    let source = "std.files.read_text(\"nested/child/missing.txt\")\n";
    let tokens = lexer::tokenize(source).unwrap();
    let program = parser::parse(&tokens).unwrap();
    let error = Interpreter::with_fs_root(&root).unwrap().execute(&program).unwrap_err();
    assert!(error.message.contains("cannot read text file"));

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn standard_path_metadata_checks_stay_inside_the_filesystem_sandbox() {
    let root = std::env::temp_dir().join(format!("mosh-paths-sandbox-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("folder")).unwrap();
    fs::write(root.join("inside.txt"), "safe").unwrap();

    assert_eq!(
        run_with_root(
            "[std.paths.is_file(\"inside.txt\"), std.paths.is_dir(\"folder\"), std.paths.is_file(\"missing.txt\")]\n",
            &root,
        ),
        run("[true, true, false]\n"),
    );

    let source = "std.paths.is_file(\"../outside.txt\")\n";
    let tokens = lexer::tokenize(source).unwrap();
    let program = parser::parse(&tokens).unwrap();
    let error = Interpreter::with_fs_root(&root).unwrap().execute(&program).unwrap_err();
    assert!(error.message.contains("do not escape the filesystem sandbox"));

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
fn legacy_file_builtins_are_confined_to_the_filesystem_sandbox() {
    let root = std::env::temp_dir().join(format!("mosh-legacy-files-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let outside = root.parent().unwrap().join("mosh-legacy-escape.txt");
    let _ = fs::remove_file(&outside);

    let source = "write_text(\"inside.txt\", \"safe\")\n[read_text(\"inside.txt\"), file_exists(\"inside.txt\"), is_file(\"inside.txt\"), file_size(\"inside.txt\")]\n";
    assert_eq!(
        run_with_root(source, &root),
        run("[\"safe\", true, true, 4]\n"),
    );

    let absolute = format!("write_text({:?}, \"escape\")\n", outside.to_string_lossy());
    for source in [
        "write_text(\"../mosh-legacy-escape.txt\", \"escape\")\n",
        absolute.as_str(),
        "create_dir(\"../mosh-legacy-escape-dir\")\n",
        "list_dir(\"../\")\n",
    ] {
        let tokens = lexer::tokenize(source).unwrap();
        let program = parser::parse(&tokens).unwrap();
        let error = Interpreter::with_fs_root(&root).unwrap().execute(&program).unwrap_err();
        assert!(error.message.contains("do not escape the filesystem sandbox"));
    }

    assert!(!outside.exists());
    assert!(!outside.with_file_name("mosh-legacy-escape-dir").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn module_imports_cannot_escape_the_filesystem_sandbox() {
    let parent = std::env::temp_dir().join(format!("mosh-import-sandbox-{}", std::process::id()));
    let root = parent.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(parent.join("outside.mosh"), "let secret = 42\n").unwrap();
    let main = root.join("main.mosh");
    fs::write(&main, "").unwrap();

    let tokens = lexer::tokenize("import \"outside-link.mosh\" as outside\noutside.secret\n").unwrap();
    let program = parser::parse(&tokens).unwrap();
    let mut interpreter = Interpreter::with_fs_root(&root).unwrap();
    interpreter.set_source_path(&main);
    let error = interpreter.execute(&program).unwrap_err();
    assert!(error.message.contains("outside the filesystem sandbox"));

    fs::remove_dir_all(parent).unwrap();
}

#[cfg(unix)]
#[test]
fn module_imports_cannot_follow_symlinks_outside_the_filesystem_sandbox() {
    use std::os::unix::fs::symlink;

    let parent = std::env::temp_dir().join(format!("mosh-import-symlink-{}", std::process::id()));
    let root = parent.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(parent.join("outside.mosh"), "let secret = 42\\n").unwrap();
    symlink(parent.join("outside.mosh"), root.join("outside-link.mosh")).unwrap();
    let main = root.join("main.mosh");
    fs::write(&main, "").unwrap();

    let tokens = lexer::tokenize("import \\"outside-link.mosh\\" as outside\\noutside.secret\\n").unwrap();
    let program = parser::parse(&tokens).unwrap();
    let mut interpreter = Interpreter::with_fs_root(&root).unwrap();
    interpreter.set_source_path(&main);
    let error = interpreter.execute(&program).unwrap_err();
    assert!(error.message.contains("outside the filesystem sandbox"));

    fs::remove_dir_all(parent).unwrap();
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

#[test]
fn standard_file_module_rejects_absolute_and_parent_traversal_paths() {
    let root = std::env::temp_dir().join(format!("mosh-stdlib-sandbox-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let outside = root.parent().unwrap().join("mosh-sandbox-escape-should-not-exist.txt");
    let _ = fs::remove_file(&outside);

    let absolute_source = format!("std.files.write_text({:?}, \"escape\")\n", outside.to_string_lossy());
    for source in [
        "std.files.write_text(\"../mosh-sandbox-escape-should-not-exist.txt\", \"escape\")\n",
        absolute_source.as_str(),
    ] {
        let tokens = lexer::tokenize(source).unwrap();
        let program = parser::parse(&tokens).unwrap();
        let error = Interpreter::with_fs_root(&root).unwrap().execute(&program).unwrap_err();
        assert!(error.message.contains("do not escape the filesystem sandbox"));
    }
    assert!(!outside.exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn standard_file_module_cannot_follow_symlink_outside_sandbox() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!("mosh-stdlib-symlink-root-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!("mosh-stdlib-symlink-outside-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, root.join("outside-link")).unwrap();

    let tokens = lexer::tokenize("std.files.write_text(\"outside-link/escaped.txt\", \"no\")\n").unwrap();
    let program = parser::parse(&tokens).unwrap();
    let result = Interpreter::with_fs_root(&root).unwrap().execute(&program);
    assert!(result.is_err(), "symlink traversal outside the sandbox must fail");
    assert!(!outside.join("escaped.txt").exists());

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(outside).unwrap();
}
