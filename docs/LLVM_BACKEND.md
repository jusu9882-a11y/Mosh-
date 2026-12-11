# Experimental LLVM backend

Mosh includes an experimental LLVM textual-IR backend exposed by the `mosh`
CLI. The interpreter remains the complete execution path for the language.

## Commands

```sh
mosh compile-ir program.mosh
mosh compile-ir program.mosh build/program.ll
mosh compile program.mosh
mosh compile program.mosh build/program
```

`compile-ir` writes LLVM IR without requiring Clang. `compile` invokes
`clang` from `PATH` to produce a native executable. The generated IR uses
opaque pointers and targets LLVM 15 or newer.

## Supported lowering

The current backend is a deliberately restricted subset, not a full compiler
for Mosh. It supports:

- Integer (`Int`/`i64`) and floating-point (`Float`/`f64`/`double`)
  scalar locals, parameters, and function return values.
- Integer literals, local reads, unary minus, addition, subtraction,
  multiplication, signed division, and remainder.
- Floating-point literals, local reads, unary minus, addition, subtraction,
  multiplication, and division.
- Integer and floating-point comparisons.
- Short-circuit logical `&` and `|` expressions.
- Named user-defined numeric functions, calls, argument-count checks, and
  numeric type mismatch checks.
- `if`/`else`, `while`, and `for` loops over literal lists and tuples.
  Literal collection loops are statically unrolled by the backend.
- Explicit checks that trap on integer division/remainder by zero and on the
  signed minimum-integer divided or remaindered by negative one overflow case.

Top-level executable statements are emitted into an `i32 @main()` entry point.
User-defined functions use `i64` or LLVM `double` return values. Locals are
stored in stack slots. Existing semantic and static type checks run before
lowering, and unsupported constructs are rejected with a code-generation error
rather than silently approximated.

## Not yet lowered

The following are not supported by the LLVM backend yet:

- Source-level `Bool` and `String` function signatures or typed local storage.
- String literals and string runtime/ownership ABI.
- Dynamic lists, tuples, dictionaries, indexing, and collection mutation.
- Dynamic iteration, general-purpose runtime iteration, and imports.
- Device APIs, Android host calls, and hardware access.
- Unsafe pointers, manual allocation, custom allocators, and C interop from
  Mosh source declarations.

The Rust runtime and interpreter support more language features than this
backend. Cargo builds the runtime as an `rlib`, a shared C ABI library (`cdylib`),
and a static archive (`staticlib`). The static archive is groundwork for
linking runtime calls into native executables; the LLVM compiler does not yet
link it automatically. The runtime cdylib now exposes C-callable owned-string helpers
(`mosh_string_new`, `mosh_string_clone`, `mosh_string_concat`,
`mosh_string_equal`, `mosh_string_data`, `mosh_string_len`, and
`mosh_string_drop`). These helpers copy validated UTF-8
into runtime-owned storage and require the same runtime to destroy it. They are
ABI building blocks only: the LLVM emitter does not yet generate calls to them,
and `.mosh` String values are still not natively executable. The matching C
header is `compiler/include/mosh_string.h`; it defines the `MoshString` layout
and declarations for all seven helpers. Concatenation creates a new owned value;
equality compares UTF-8 contents. C callers must initialize output storage
through `mosh_string_new`/`mosh_string_clone`, must not free or modify the
payload fields directly, and must call `mosh_string_drop` exactly once for each
successfully initialized value. A borrowed data pointer remains valid only
while its owning string is alive. Use the interpreter for programs requiring
unsupported features.

## Platform notes

The IR emitter is written in pure Rust and is platform-independent. Native
executable generation requires a compatible Clang/LLVM toolchain on the host.
CI currently verifies Rust tests and C/C++ ABI consumers on Linux and Windows,
builds native integer/Float examples with Clang on Linux, and cross-compiles
the Android runtime plus an installable sensor demo APK. These checks do not
mean that the restricted LLVM backend or the Android sensor demo has been
physically tested on every target device.
