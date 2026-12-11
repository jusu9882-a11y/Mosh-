# MOSH

**Mosh is a general-purpose programming language implemented in Rust.** Its primary execution path is a tree-walk interpreter; an experimental LLVM native backend is also available for a deliberately limited language subset.

Mosh source files use the `.mosh` extension. The `@` character starts a comment.

## Language direction

- **Execution model:** interpreter-first, with an experimental LLVM native backend
- **Implementation language:** Rust
- **Source files:** `.mosh`
- **Comments:** `@`
- **Runtime values:** integers, floats, strings, booleans, nil, mutable lists, string-keyed dictionaries, and immutable tuples
- **Current priority:** a complete, dependable interpreter, useful standard library, module system, REPL, diagnostics, and tests

The LLVM backend is not yet a complete implementation of the Mosh language. It currently lowers a restricted integer-oriented subset; unsupported syntax and types are rejected rather than silently approximated. There is no bytecode VM. Use the interpreter for the full currently implemented language.

## Reference parameter contracts

The static type checker supports call-scoped reference parameters:

- `value: &T` accepts `&place` and `&mut place` (a mutable reference may be reborrowed as shared).
- `value: &mut T` accepts only `&mut place`.
- A reference parameter must be called with an explicit borrow; passing an ordinary value is a type error.
- For backward compatibility, existing value-typed parameters still accept temporary explicit borrows; new code should use `&T` or `&mut T` to declare the contract.
- Multiple shared borrows may coexist. The ownership checker rejects overlapping exclusive/shared or exclusive/exclusive borrows.
- Reference values cannot be declared as local variables or nested in collection/tuple types.

Example:

```mosh
function inspect(value: &String):
    print(value)

function update(value: &mut String):
    value = "updated"

let message = "hello"
inspect(&message)
mut editable = "before"
update(&mut editable)
```

**Lifetime-origin analysis:** the source ownership pass now assigns every declared reference parameter a symbolic origin tied to the caller's original owner. Forwarding `&value` from another reference parameter preserves that original origin rather than treating the forwarding parameter as a new owner. A reference-return body is checked against this provenance: returning an input reference is the only currently recognized safe origin; returning a local, temporary, or ordinary by-value parameter is rejected with an origin-specific diagnostic. Call-scoped borrows also retain and validate their origin until the call borrow scope closes.

**Lifetime policy:** Mosh currently uses conservative body-based origin inference for returned references: every return path must resolve to the same reference input parameter. A function may accept several reference inputs, but it must return the same one on every path; returning different inputs across branches is rejected as ambiguous. Returning a local, temporary, or ordinary by-value parameter is rejected. Forwarding through other reference-returning functions is tracked back to the original input. The interpreter carries returned references as non-owning weak handles to the original caller cell, so a reference cannot keep a dead local alive; dereferencing a dead origin fails at runtime. Reference values cannot be stored in local variables or aggregates and should be forwarded directly to another call. Named lifetime labels are supported directly on reference types, for example `function forward(value: &'a String) -> &'a String:`. A returned `'a` must be tied to a reference input carrying the same label, and every return path must still resolve to one consistent input binding. Mismatched or unbound labels are rejected. Lifetime labels do not yet support arbitrary multi-origin branch joins, closure captures, or reference-containing struct fields.

Lexical owner scopes now have explicit destruction tracking in the ownership engine. Scope exit atomically refuses to destroy an owner while a borrow rooted in that scope remains active, marks successfully closed owners as out of scope, and rejects later reads or borrows through those owner identities. Moved-state records for dead bindings are cleared.

## Current interpreter features

- Run a `.mosh` file with `mosh run file.mosh`.
- Interactive REPL with multi-line compound blocks.
- Variables declared with `let` and `mut`.
- Integers, floats, strings, booleans, and nil.
- Arithmetic, comparisons, and boolean operators.
- `if` / `else`, `while`, and `for` loops.
- Named functions and return values.
- Built-ins: `print()`, `input()`, `len()`, `push()`, and `pop()`.
- Numeric and conversion helpers: `abs()`, `sqrt()`, `floor()`, `ceil()`, `round()`, `pow()`, `min()`, `max()`, `sum()`, `int()`, `float()`, `str()`, and `type()`.
- `range()` creates bounded integer sequences with optional start and step arguments.
- Mutable and nested lists, positive/negative indexing, and indexed assignment.
- String-keyed dictionaries with lookup, insertion/update, deterministic key iteration, `keys()`, `has_key()`, and `remove()`.
- Immutable tuples, including empty and single-element tuples, indexing, iteration, and `len()`.
- Collection helpers: `sorted()` returns a sorted copy of a list or tuple, `reverse()` returns a reversed copy (or reversed string), and `values()` returns dictionary values in sorted-key order.
- String helpers: `upper()`, `lower()`, `trim()`, `trim_start()`, `trim_end()`, `contains()`, `starts_with()`, `ends_with()`, `replace()`, `split()`, and `join()`.
- Filesystem helpers: `read_text()`, `write_text()`, `append_text()`, `file_exists()`, and `create_dir()`.
- Path helpers: `path_join()`, `is_file()`, `is_dir()`, `file_size()`, `list_dir()` (sorted names), `current_dir()`, and `absolute_path()`.
- Runtime exceptions with `try:`, `catch error:`, and `raise value`.
- Top-level module imports using `import "module.mosh" as module`, with isolated namespaces, relative paths from the importing file, successful-module caching, and circular-import detection.
- Runtime diagnostics with source line and column, plus a loop iteration safety limit.
- Device capability introspection through `device.<module>.is_supported()`, `is_available()`, `capabilities()`, `status()`, `permission()`, and explicit `request_permission()` calls. Without a registered native host adapter, modules truthfully report unsupported.

**Filesystem and import security:** interpreter file operations and module imports are confined to a filesystem root. `Interpreter::new()` uses the process working directory; embedded hosts can select a root with `Interpreter::with_fs_root(path)`. Absolute paths, parent traversal, and symlink paths that resolve outside the root are rejected. File reads, writes, metadata checks, directory creation/listing, and module-source reads use capability-rooted filesystem access. This is a filesystem boundary, not a complete process sandbox: environment and network APIs still use host process permissions, and Mosh programs must not be treated as isolated from the host.

## Quick start

Build the interpreter:

```sh
cd compiler
cargo build --bin mosh
```

Run a program:

```sh
cargo run --bin mosh -- run ../examples/collections.mosh
cargo run --bin mosh -- run ../examples/dictionaries.mosh
cargo run --bin mosh -- run ../examples/tuples_strings.mosh
cargo run --bin mosh -- run ../examples/standard_library.mosh
cargo run --bin mosh -- run ../examples/device_capabilities.mosh
```

Start the REPL:

```sh
cargo run --bin mosh
```

## Android hardware sensor inventory

On Android hosts, `device.sensors.is_supported()` and `device.sensors.is_available()` report SensorManager availability. `device.sensors.list()` returns the actual sensor inventory with type, name, vendor, version, maximum range, resolution, power, and wake-up metadata. This is an inventory API, not a live sensor stream; sampling and event subscriptions are not implemented yet. Other platforms report unsupported unless their native adapter supplies the sensor inventory.

Android also exposes `device.wifi.is_supported()` / `is_available()` for Wi-Fi hardware and active Wi-Fi transport, and `device.nfc.is_supported()` / `is_available()` for NFC hardware and enabled state. These are status APIs only: Wi-Fi scanning/connection and NFC tag reading/emulation are not implemented.

~~~mosh
let sensors = device.sensors.list()
print(sensors)
~~~

## Networking and HTTP client

The `net` and `web` namespaces provide synchronous, bounded client-side networking:

- `net.dns.resolve(host, port)` returns the resolved socket addresses.
- `net.tcp.request(address, request, timeout_ms)` sends UTF-8 data over TCP and reads the response until the peer closes its write side.
- `web.http.get(url, timeout_ms, headers)` performs an HTTP/1.x GET. `web.http.post(url, body, timeout_ms, headers)` sends a UTF-8 text body using `Content-Type: text/plain; charset=utf-8`. The timeout and headers arguments are optional; headers are string-to-string dictionaries. Runtime-managed fields (`Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `User-Agent`, and `Accept`) cannot be overridden. Header names and values are validated to prevent request injection; case-insensitive duplicate names are rejected. Both return a dictionary containing `status`, `headers`, and `body`. POST requests switch to GET for 301/302/303 redirects and preserve the method and body for 307/308. Authorization, cookie, and proxy-authorization headers are withheld when a redirect changes origin.

Network timeouts must be between 1 and 60000 milliseconds (HTTP defaults to 10 seconds). TCP and HTTP responses are limited to 8 MiB. HTTP/1.0 and HTTP/1.1 are supported over both `http://` and `https://`; HTTPS uses Rustls and the WebPKI root set to validate server certificates and names. `web.http.get` follows up to five HTTP redirects (301, 302, 303, 307, and 308), including absolute, scheme-relative, root-relative, and path-relative `Location` values. Compression, WebSockets, UDP, and server sockets are not implemented yet. Network operations use the host's normal network permissions and are not a sandbox.

## Namespaced standard-library modules

The standard library exposes focused namespaces in addition to the top-level convenience built-ins:

- `std.strings`: `upper`, `lower`, `trim`, `trim_start`, `trim_end`, `contains`, `starts_with`, `ends_with`, `replace`, `split`, and `join`.
- `std.collections`: `len`, `push`, `pop`, `keys`, `has_key`, `remove`, `values`, `sorted`, `reverse`, `range`, and `sum`.
- `std.math`: `abs`, `sqrt`, `floor`, `ceil`, `round`, `pow`, `min`, and `max`.

These namespaced functions reuse the same runtime implementations and argument validation as their top-level counterparts. See `examples/namespaced_std.mosh` for a runnable example.

## Standard file module

The `std.files` module exposes real filesystem operations:

- `read_text(path)` reads UTF-8 text.
- `write_text(path, text)` creates or replaces a file.
- `append_text(path, text)` appends UTF-8 text, creating the file when needed.
- `exists(path)`, `is_file(path)`, and `is_dir(path)` inspect filesystem entries.
- `file_size(path)` returns the file size in bytes.
- `create_dir(path)` creates a directory and missing parents.
- `list_dir(path)` returns sorted entry names.

These are actual filesystem operations, confined to the interpreter's configured filesystem root. Paths must be non-empty relative paths and cannot traverse above the root. Symlinks that resolve outside the root are rejected. The CLI defaults the root to its working directory; embedding applications can set a narrower root with `Interpreter::with_fs_root(path)`. The boundary applies to Mosh filesystem APIs and imports; it does not sandbox unrelated process, environment, or network capabilities.

## Standard path module

The `std.paths` module provides platform-aware path operations using Rust's native path semantics:

- `std.paths.join(left, right)` joins two path components.
- `file_name(path)`, `extension(path)`, `stem(path)`, and `parent(path)` return path components or `nil` when absent.
- `is_absolute(path)`, `is_file(path)`, and `is_dir(path)` inspect path form or the current filesystem.

These operations do not create, delete, or modify files. `is_file()` and `is_dir()` check entries within the configured filesystem root; the other path helpers operate on path strings without accessing the filesystem.

## Standard environment module

The read-only `std.env` module exposes process metadata without changing the host process environment:

- `std.env.get(name)` returns a string or `nil`; `std.env.get(name, default)` returns the supplied default when missing.
- `std.env.has(name)` checks whether a variable exists, including non-Unicode values.
- `std.env.args()` returns command-line arguments after the executable name.
- `std.env.current_exe()` returns the running interpreter executable path.

Environment values and command-line arguments are host-provided data. The module does not mutate environment variables or launch subprocesses.

## Device namespace

Mosh exposes a capability-first `device` namespace. For example:

```mosh
let camera = device.camera.capabilities()
if device.camera.is_supported():
    print(device.camera.permission())
else:
    print(camera[\"limitations\"])
```

Available introspection methods are `is_supported()`, `is_available()`, `capabilities()`, `status()`, and `permission()`. `request_permission()` is an explicit operation and may trigger a host OS permission prompt only when a real adapter is installed. It returns a permission-state string or raises a structured runtime error. The default CLI/REPL host has no native adapter, so hardware modules report unsupported; this is intentional, not simulated device support. The Linux/Android procfs/sysfs backend also exposes real battery telemetry through `device.battery.read()`, memory telemetry through `device.memory.read()` (also available as `device.ram.read()`), CPU information through `device.cpu.read()`, and mounted-volume inventory through `device.storage.volumes()` (also available as `device.fs.volumes()`). It reports capacity, charging state, voltage, current, temperature, and technology where the kernel exposes those attributes. Camera capture, Wi-Fi scanning, Bluetooth discovery, and other hardware operations remain unavailable until their native adapters are implemented.

## Embedding the interpreter

The `moshc` Rust library exposes the interpreter and device backend contracts so a native host can inject its real platform adapter instead of relying on the CLI default:

```rust
use std::sync::Arc;
use moshc::device::SysfsBackend;
use moshc::interpreter::Interpreter;
use moshc::{lexer, parser};

let backend = Arc::new(SysfsBackend::system());
let mut interpreter = Interpreter::with_device_backend(backend);
let tokens = lexer::tokenize("device.battery.is_supported()\n")?;
let program = parser::parse(&tokens)?;
let result = interpreter.execute(&program)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

A platform host should implement `DeviceBackend` using the relevant native APIs and inject it with `Interpreter::with_device_backend`. The default CLI backend is intended for Linux/Android procfs/sysfs telemetry; iOS and Windows require their own adapters.

## C ABI embedding

Mosh also builds a C-compatible shared library. The public header is 'compiler/include/mosh.h'; the runtime returns JSON result strings and all returned strings must be released with 'mosh_string_free()'. Each runtime handle is single-threaded and host calls must be serialized. The Android JNI/Kotlin wrapper is provided under 'platform/android'; it uses Android BatteryManager for battery telemetry and still requires an Android NDK build and physical-device validation. Swift and Windows-specific language bindings are not included yet.

Build it with:

~~~sh
cd compiler
cargo build --release --lib
~~~

See 'docs/HOST_INTEGRATION.md' for the ownership rules and ABI contract.

## Experimental LLVM native backend

The CLI exposes two experimental native compilation commands:

- `mosh compile-ir file.mosh [output.ll]` writes LLVM IR.
- `mosh compile file.mosh [output]` invokes `clang` to produce a native executable; Clang must be installed and available on `PATH`.

The current backend supports integer locals and assignments, integer arithmetic, comparisons and boolean conditions, `if/else`, `while`, statically unrolled `for` loops over literal lists/tuples, and user-defined integer functions with integer parameters and return values. Division by zero and signed `i64` division/remainder overflow trap rather than executing an LLVM poison operation.

Important limitations: this is not yet full-language native compilation. Float/string/collection runtime semantics, dynamic iteration, general runtime calls, complete type lowering, and many interpreter features are not implemented in the LLVM backend. The native backend is currently a host-target Clang path; Android's sensor demo verifies the Android host library/JNI integration, not native LLVM code generation on Android. Continue using `mosh run` for general Mosh programs.

## CLI

- `mosh` or `mosh repl` — start the interactive interpreter.
- `mosh run file.mosh` — execute a source file.
- `mosh check file.mosh` — run the currently supported semantic and type diagnostics; interpreter-only imports are explicitly rejected by this command.
- `mosh lex file.mosh` — inspect tokens.
- `mosh parse file.mosh` — inspect the parsed syntax tree.
- `mosh --version` — print the interpreter version.

## Static collection type checking

The `mosh check` command performs static checks for collection annotations and element types. Parameterized annotations include:

```mosh
let scores: List<Int> = [10, 20, 30]
let ages: Dict<String, Int> = {"Ada": 36}
let person: Tuple<String, Int> = ("Ada", 36)

let first_score: Int = scores[0]
let person_name: String = person[0]

function first(items: List<String>) -> String:
    return items[0]
```

The checker preserves these types through variable bindings, function parameters and returns, deeply nested indexing and indexed mutation, iteration, and collection built-ins. `push()` and `pop()` preserve list element types; `keys()`, `values()`, `has_key()`, and `remove()` validate dictionary key/value types and expose their result types; `sorted()` and `reverse()` preserve supported sequence element types. String `split()` and `join()` are also checked as `List<String>` and `String` operations. Built-in argument counts and relevant argument types are checked against runtime contracts. An unannotated empty list can acquire its element type from its first `push()` call; later pushes and indexed reads are checked against that inferred element type. An unannotated empty dictionary can acquire its key and value types from its first indexed assignment; later keys and values are checked against those inferred types.

Nested generic collection annotations are supported recursively, including `List<List<Int>>`, `Dict<String, List<Int>>`, and tuples containing nested collection types. The checker preserves nested types through indexing, function parameters and returns, and compatibility checks. Legacy unparameterized `List`, `Dict`, and `Tuple` annotations remain accepted for compatibility. These are static diagnostics; the runtime collection representation remains the existing list/dictionary/tuple value model.

## Example

```mosh
@ A first Mosh collection program

mut fruits = ["Mango", "Apple", "Orange"]
print(fruits[0])
print(len(fruits))
push(fruits, "Banana")

for fruit in fruits:
    print(fruit)

mut total = 0
for number in [1, 2, 3, 4]:
    total = total + number
print(total)
```

## Test runner

Use assert() in a .mosh file and run it with the test command:

~~~mosh
assert(2 + 2 == 4)
assert(std.stats.mean([2, 4, 6]) == 4.0, "mean calculation failed")
print("All checks passed")
~~~

Run it with mosh test tests/my_tests.mosh. A passing file prints a PASS result; a failed assertion or runtime error returns a non-zero exit code. The command executes one file at a time and does not yet discover test directories or provide test fixtures/mocking.

## Standard descriptive statistics

The standard library includes std.stats for numeric lists and tuples:

~~~mosh
let samples = [2, 4, 4, 4, 5, 5, 7, 9]
print(std.stats.mean(samples))
print(std.stats.median(samples))
print(std.stats.variance(samples))
print(std.stats.standard_deviation(samples))
~~~

Variance is population variance (the sum of squared deviations divided by the number of values). Inputs must be non-empty lists or tuples containing only finite integers and floats. Results are returned as floats; invalid values and numeric overflow produce runtime errors.

## Host-provided AI integration

Mosh exposes an optional ai namespace backed by a host-supplied Rust provider. It does not bundle a model, API key, cloud service, or network transport. Without a configured provider, ai.text.is_available() and ai.embeddings.is_available() return false, and generation returns AI_UNAVAILABLE.

~~~mosh
if ai.text.is_available():
    print(ai.text.provider())
    print(ai.text.models())
    let result = ai.text.generate("Explain Mosh ownership", {
        "max_tokens": 256,
        "temperature": 0.2
    })
    print(result["text"])
else:
    print("No AI provider configured")
~~~

A host may implement a local model adapter, a cloud API adapter, or an application-managed provider. Provider selection, credentials, network access, consent, and privacy controls remain the host application's responsibility. See docs/HOST_INTEGRATION.md for the Rust integration contract. The C ABI and Android JNI wrapper do not yet expose AI provider injection.

## Ecosystem architecture

Mosh's planned general-purpose runtime architecture and staged roadmap are documented in [docs/ECOSYSTEM_ARCHITECTURE.md](docs/ECOSYSTEM_ARCHITECTURE.md). The document separates implemented capabilities from future namespaces and defines the module, host-adapter, permission, resource-lifecycle, and security contracts.

## Development principles

1. The interpreter is the product; keep it usable as features grow.
2. Implement features end-to-end with regression tests.
3. Keep runtime behavior, diagnostics, and documentation consistent.
4. Clearly distinguish implemented features from planned work.
5. Do not claim a feature is complete until code and tests verify it.

## Repository layout

- `compiler/` — Rust implementation of the interpreter, lexer, parser, and diagnostics.
- `examples/` — runnable Mosh programs.
- `docs/` — language specification and design documentation.

## License

No license has been selected yet. Until one is added, the repository's contents are not granted an open-source license by default.
