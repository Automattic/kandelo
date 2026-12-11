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
