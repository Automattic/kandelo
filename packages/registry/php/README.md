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

## OPcache memory

[The private OPcache mapping](patches/0007-map-opcache-shared-memory-private-on-wasm.patch)
maps OPcache's shared memory `MAP_PRIVATE`. Each process, such as each
PHP-FPM worker, owns its own cache, and a worker compiles again a script that
another worker cached. With `opcache.preload_user`, the preload child passes
its result to the parent through an unlinked temporary file. Caching stays
disabled by default; set `opcache.enable=1`, and `opcache.enable_cli=1` for
the command-line interpreter. To share compiled scripts between processes, use
`opcache.file_cache` with `opcache.file_cache_only=1`, as Kandelo's PHP-FPM
images do.

Kandelo merges a `MAP_SHARED` mapping across processes at syscall boundaries
([POSIX status](../../../docs/posix-status.md#known-posix-gaps)), so one cache
shared by all workers is not available. The upstream `ext/opcache/tests` cover
the port. `ext/opcache/tests/gh9164.phpt` fails because it expects a script
that a forked child cached to be in the parent's cache.
