# Initial LLVM backend

Mosh now has an experimental LLVM textual-IR backend exposed by the `mosh` CLI.

## Commands

```sh
mosh compile-ir program.mosh
mosh compile-ir program.mosh build/program.ll
mosh compile program.mosh
mosh compile program.mosh build/program
```

`compile-ir` writes LLVM IR and does not require Clang. `compile` invokes
`clang` from `PATH` to produce a native executable. The generated IR uses
opaque pointers and therefore targets LLVM 15 or newer.

## Current lowering boundary

The first backend slice supports straight-line top-level programs containing:

- initialized integer locals;
- assignments to existing integer locals;
- integer literals and local reads;
- unary minus;
- integer `+`, `-`, `*`, `/`, and `%`;
- expression statements and an optional final return.

The backend emits an LLVM `i32 @main()` entry point and stores local values in
stack slots. Semantic and static type checks run before lowering.

Control flow, user-defined function lowering/calls, strings, floats, collections,
imports, device APIs, and unsafe-memory operations are not yet lowered. They
return a code-generation error instead of producing misleading or incorrect
native code. The interpreter remains the complete execution path for the
language features it supports.

## Platform notes

The IR emitter itself is pure Rust and platform-independent. Native executable
generation depends on a compatible Clang/LLVM installation on the host. The
Windows, Linux, and Android CI jobs continue to validate the existing runtime
and native ABI; they do not imply that every platform has a packaged Mosh
native compiler yet.
