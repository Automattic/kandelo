# PHP on Kandelo

The PHP package provides the command-line interpreter and PHP-FPM with optional
extensions.

## Structural comparisons

[The WebAssembly comparison guard](patches/0001-bound-structural-comparison-on-wasm.patch)
gives recursive array and object comparisons a shared budget of 256 structural
comparison frames. Some nested values use more than one frame per level because
Zend compares both a container and its properties. PHP throws a catchable
`Error` when the budget is exhausted. Each request and fiber has its own
budget, and Zend restores the previous depth after a bailout.

The engine call stack is separate from the [SDK's linear-memory stack](../../../docs/sdk-guide.md#why-an-8-mib-main-thread-stack).
The upstream `Zend/tests/gh18572.phpt` and the package's
`Zend/tests/wasm_structural_comparison_guard.phpt` cover the guard.

## Automatic recursion limit

Zend reports the actual linear stack bounds returned by `pthread_getattr_np`.
The default `zend.max_allowed_stack_size=0` caps the automatic recursion check
at Zend's 2 MiB WebAssembly default, or the available linear stack size if it
is smaller. That keeps the default PHP check inside the engine's separate
WebAssembly call stack budget for the upstream property-hook recursion tests.
An explicit `zend.max_allowed_stack_size` setting still controls the Zend
check. WebAssembly host limits can apply before that setting is reached.

## Fibers

Wasm cannot switch stacks, so Zend's assembly and `ucontext` fiber backends
cannot work. [A third backend](patches/0007-run-fibers-on-kandelo-continuations.patch)
makes each fiber a guest-local continuation of the SDK
(`sdk/kandelo/continuation`). `wasm-fork-instrument` rewrites the functions
that can be on a fiber's stack when it suspends, so they save their frames in
guest memory and later resume from them.

A continuation suspends only to the context that entered it, while Zend
switches between any two fibers. So the main context enters every fiber: a
fiber names the context to switch to and suspends, and the main context enters
that one.

Fiber stacks have no guard page, because Kandelo cannot protect pages. Zend's
own recursion limit is computed from the fiber's stack and throws an `Error`
first. C code that recurses without checking that limit, such as `print_r()`,
is stopped at the end of the fiber's stack by the SDK's stack guard, which ends
the process with `SIGSEGV`.

A fiber can suspend while functions of an extension loaded at run time, such as
`curl.so`, are on its stack.

The programs are instrumented as they were linked. `wasm-opt` cannot run before
instrumentation in a program that links the continuation provider
([fork optimization profiles](../../../docs/package-management.md)).
