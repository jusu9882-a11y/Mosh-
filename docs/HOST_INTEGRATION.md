# Embedding Mosh in native applications

## Supported integration surfaces

Mosh currently provides two host integration surfaces:

1. A Rust library (moshc) that exposes Interpreter and DeviceBackend.
2. A C ABI shared library (libmoshc.so on Linux/Android, with platform-specific library naming on other targets) with a public header at compiler/include/mosh.h.

The C ABI provides interpreter creation, source evaluation, version retrieval, copied camera-frame and sensor-event submission, and owned-string cleanup. The public header declares every exported host-facing operation in this surface. Android includes a JNI/Kotlin host wrapper that injects the Android framework device backend and forwards copied CameraX luminance frames.

## Build

From the repository:

~~~sh
cd compiler
cargo build --release --lib
~~~

For Android, build for the intended Android NDK Rust target and package the resulting shared object in the matching ABI directory of the Android application. The NDK toolchain and target configuration must be installed by the host build environment; a desktop Linux build is not an Android binary.

## C API

Include compiler/include/mosh.h and link the Mosh shared library.

~~~c
#include "mosh.h"
#include <stdio.h>

int main(void) {
    MoshRuntime *runtime = mosh_runtime_new();
    if (runtime == NULL) return 1;

    char *result = mosh_runtime_eval(runtime, "let answer = 40 + 2\nanswer\n");
    if (result != NULL) {
        puts(result); /* JSON result */
        mosh_string_free(result);
    }

    mosh_runtime_free(runtime);
    return 0;
}
~~~

Every string returned by mosh_runtime_eval or mosh_runtime_version is owned by the Mosh library and must be released exactly once with mosh_string_free. Do not call free() from the host allocator. Camera bytes and sensor float arrays are copied into Mosh-owned memory before their submission functions return; the caller may reuse its input buffer afterward.

Evaluation returns a JSON object with either ok: true and a string-valued value, or ok: false and an error message. The value is the final expression result. Mosh print() writes to the process standard output; this ABI version does not capture or redirect it.

## Threading and lifetime

- A runtime handle is single-threaded. Serialize all evaluations using one handle.
- Do not free a handle while an evaluation is running.
- Do not reuse a handle after mosh_runtime_free.
- Pass valid NUL-terminated UTF-8 source strings.
- Never pass arbitrary or stale pointers to the ABI. Sensor submission requires a positive sensor type, 1–16 finite float values, and a live runtime. A rejected sensor reading does not replace the last accepted reading.
- Panics are caught at the ABI boundary and converted to an error JSON result where possible.


## Native C calls from the Rust embedding API

The Rust interpreter host API can invoke a validated `CFunctionDeclaration` through `Interpreter::invoke_c_function`. The currently executable scalar adapters are intentionally narrow:

- `CInt -> CInt` with one integer argument.
- `CDouble -> CDouble` with one finite numeric argument.
- `(CDouble, CDouble) -> CDouble` with two finite numeric arguments.

Example Rust host setup:

```rust
use moshc::c_abi::CFunctionDeclaration;
use moshc::interpreter::{Interpreter, Value};

let runtime = Interpreter::new();
let declaration = CFunctionDeclaration::new(
    "C", "libm.so.6", "cos", &["CDouble"], "CDouble"
)?;
let result = unsafe {
    runtime.invoke_c_function(&declaration, &[Value::Float(0.0)])
}?;
assert_eq!(result, Value::Float(1.0));
```

This is an embedding-host API, not yet an `.mosh` source-language declaration or call. The embedding host must trust the named library and guarantee that the symbol really implements the declared C ABI; the call is unsafe because a mismatched native signature can cause undefined behavior. Pointer arguments, C strings, structs/unions, callbacks, variadic calls, multi-argument interpreter calls, and source-level `extern "C"` execution are not supported by this bridge.


### Registering a native function for Mosh source calls

An embedding host can register a validated scalar declaration before executing a program. The registered name is then callable using ordinary Mosh call syntax:

```rust
let mut runtime = Interpreter::new();
let abs = CFunctionDeclaration::new(
    "C", "libc.so.6", "abs", &["CInt"], "CInt"
)?;
unsafe { runtime.register_c_function("native_abs", abs)?; }

let tokens = moshc::lexer::tokenize("native_abs(-41)\\n")?;
let program = moshc::parser::parse(&tokens)?;
let result = runtime.execute(&program)?;
```

The registration and invocation are unsafe host operations: only register libraries and symbols that the host trusts and whose real binary ABI matches the declaration. Mosh source does not load arbitrary libraries itself. Registered native functions are interpreter-instance bindings and are not automatically inherited by imported module interpreters. Before execution, hosts can also pass the same `(binding_name, declaration)` pairs to `moshc::typecheck::check_with_c_functions(&program, &bindings)` so native calls participate in static argument and return-type checking. The checker currently accepts only `CInt -> CInt`, `CDouble -> CDouble`, and `(CDouble, CDouble) -> CDouble`; unsupported pointer or aggregate signatures are rejected rather than treated as dynamically typed. Current executable source-call signatures remain one-argument `CInt -> CInt` and `CDouble -> CDouble`; pointer and reference arguments are rejected.

## Device backends

The default C ABI runtime uses the Linux/Android procfs/sysfs backend where available. The Android JNI wrapper injects an Android framework backend for battery telemetry and composes the procfs/sysfs backend for memory, CPU, and storage. Rust hosts can inject a custom DeviceBackend through Interpreter::with_device_backend.

The C ABI currently uses the default backend; a C callback table for custom native device backends is not yet part of the ABI. The Android JNI entry point accepts an AndroidDeviceHost object for battery and SensorManager callbacks and forwards validated, copied CameraX luminance frames into Rust-owned memory. Sensor inventory metadata is available through `device.sensors.list()`. Wi-Fi active-transport status and NFC hardware/enabled status are also exposed; live sensor event streams, Wi-Fi scanning/connection, Bluetooth operations, NFC tag operations, GPS, and microphone still need dedicated adapters. Native evaluation runs semantic name resolution and static type checking before executing source, matching the CLI file runner. iOS protected-resource APIs and Windows WinRT/Win32 APIs still require dedicated platform adapters and physical-device verification.

## Calling native C libraries from Rust hosts

The Rust library exposes a deliberately explicit dynamic-loading API in `moshc::c_library::CLibrary`. It can load a shared library and invoke these fixed scalar C signatures:

- `int function(void)`
- `int function(int)`
- `int function(int, int)`
- `double function(double)`
- `void function(void)`

Example:

~~~rust
use moshc::c_library::CLibrary;

// SAFETY: trust the library and verify the exported symbol's exact C signature.
let library = unsafe { CLibrary::open("libexample.so")? };
// SAFETY: example_add must be exported as int example_add(int, int).
let sum = unsafe { library.call_i32_2(b"example_add\\0", 20, 22)? };
assert_eq!(sum, 42);
~~~

The library handle owns the loaded module and must remain alive while its symbols are used. Every call is `unsafe`: the caller is responsible for selecting the exact symbol and matching its actual C ABI signature. A mismatched signature can cause undefined behavior. Missing libraries and symbols are returned as errors rather than panics.

The `moshc::c_abi` module separately validates scalar signature types (`CVoid` as return-only, `CBool`, `CChar`, `CUChar`, `CShort`, `CUShort`, `CInt`, `CUInt`, `CLongLong`, `CULongLong`, `CSize`, `CFloat`, `CDouble`, and opaque `CPtr`) and range-checks scalar marshalling.

This is a Rust-host integration API. The parser also supports top-level `.mosh` declarations using `extern "C"` syntax; the host must explicitly register the parsed declarations before executing source. Struct-by-value layouts, C strings, variadic calls, callbacks, automatic pointer ownership, and safe pointer dereferencing remain unsupported. Do not pass pointers until a separate ownership/lifetime contract is in place.

### Parsing and registering source-level extern declarations

A source file may place top-level native declarations alongside ordinary Mosh statements:

```mosh
extern "C" function native_cos(value: CDouble) -> CDouble from "libm.so.6"
let answer: Float = native_cos(0.0)
```

The parser returns the executable program and native declarations separately. The embedding host then opts into the unsafe native boundary explicitly:

```rust
let tokens = moshc::lexer::tokenize(source)?;
let parsed = moshc::parser::parse_with_extern_c(&tokens)?;
let mut runtime = Interpreter::new();

// SAFETY: the host has verified the actual exported symbol ABI.
unsafe { runtime.register_extern_c_declarations(&parsed.declarations)?; }

let result = runtime.execute(&parsed.program)?;
```

The symbol name is currently also the Mosh binding name; aliases are not supported. Parsing does not load libraries or execute native code. Registration is a separate unsafe host decision. Static checking of registered calls currently supports only `CInt -> CInt`, `CDouble -> CDouble`, and `(CDouble, CDouble) -> CDouble`.

## Security

The interpreter is not a sandbox. Filesystem operations and imported modules run with the host process's operating-system privileges. Do not execute untrusted Mosh source in a privileged host process.


## Host-provided AI backend

The Rust API supports optional AI providers without bundling models, credentials, or network access. Implement moshc::AiBackend, then construct the interpreter with Interpreter::with_ai_backend(Arc::new(provider)).

~~~rust
use std::sync::Arc;
use moshc::{AiBackend, AiError, AiGenerationRequest, AiGenerationResponse, Interpreter};

struct MyProvider;

impl AiBackend for MyProvider {
    fn provider_name(&self) -> &str { "my-provider" }
    fn is_available(&self) -> bool { true }

    fn generate_text(
        &self,
        request: &AiGenerationRequest,
    ) -> Result<AiGenerationResponse, AiError> {
        // Call your selected local or remote model here.
        // Keep credentials in the host; never place them in Mosh source.
        let generated = format!("Provider received: {}", request.prompt);
        Ok(AiGenerationResponse {
            text: generated,
            provider: self.provider_name().into(),
            model: request.model.clone().unwrap_or_else(|| "default".into()),
            input_tokens: None,
            output_tokens: None,
            finish_reason: Some("stop".into()),
        })
    }
}

let mut interpreter = Interpreter::with_ai_backend(Arc::new(MyProvider));
~~~

Override models() to report available model identifiers. Override supports_embeddings() and create_embedding() only when the provider genuinely implements embeddings. The runtime validates prompts, generation limits, temperatures, response sizes, provider metadata, and embedding vectors. Providers must return typed AiError values for unavailable services, invalid requests, and provider failures.

Mosh exposes these source-level calls:

- ai.text.is_available(), ai.text.provider(), ai.text.models()
- ai.text.generate(prompt, options?), with optional model, max_tokens, and temperature
- ai.embeddings.is_available(), ai.embeddings.create(text, model?)

The default interpreter has no AI provider configured. The C ABI and Android JNI host do not yet provide AI backend injection; this Rust trait is the current supported integration surface.
