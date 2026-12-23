# LLVM-WASM64-REF-TEST-NARROWS-INDEX

Status: confirmed on LLVM 23.1.3. Not filed.

## Defect

`__builtin_wasm_test_function_pointer_signature` (the
`llvm.wasm.ref.test.func` intrinsic) reads the function pointer's table entry
and tests its type with `ref.test`. For wasm64 the backend emits
`i32.wrap_i64` before `table.get`. A wasm64 module's indirect function table
has 64-bit indices, so `table.get` takes an `i64`, and every engine rejects
the module. `call_indirect` through the same pointer passes the `i64`.

## Why Kandelo is affected

The SDK tests a function's type before a call through a function pointer
without a prototype (docs/sdk-workarounds.md, `unprototyped-call`). Without the workaround, no wasm64 program with such a call
would load.

## Workaround and its cost

On wasm64 the SDK's compiler plugin emits the same three instructions as
inline assembly (`UnprototypedCallPass::hasType` in
`sdk/src/plugin/KandeloCallTypes.cpp`). LLVM copies the operands through
locals and cannot move or merge the test. Only wasm64 code with such calls
pays for it.

## Evidence

`repro/run.sh` compiles a one-line function with the pinned clang. The
wasm64 module fails validation at `table.get`. The same source for wasm32,
and a wasm64 call through the same pointer, give valid modules.

## Why this is not a Kandelo defect

The reproduction uses only clang, wasm-ld and Node.js.

## Draft upstream report

Not filed. Project: LLVM, WebAssembly backend.

Title: [WebAssembly] `__builtin_wasm_test_function_pointer_signature` emits
invalid code for wasm64

The lowering of `llvm.wasm.ref.test.func` wraps the function pointer to i32
before `table.get`. For wasm64, `__indirect_function_table` is a table with
i64 indices, so the module does not validate. Expected: `table.get` with the
i64 pointer, as `call_indirect` does. Attachment: `repro/run.sh`.

## Removal criteria

The pinned clang no longer reproduces. Then delete the wasm64 branch in
`hasType` and retire the entry.
