import type { AuditAllowance } from "../support/wasm-memory-write-audit";

export const nativeForkFixtureMemoryAllowances: readonly AuditAllowance[] = [
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_bootstrap.cjs::instantiate::wasm-instance-authority::new WebAssembly.Instance(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The bootstrap fixture owns its process instance, one-page staging memories and local observer imports; it does not instantiate the running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_bootstrap.cjs::instantiate::wasm-memory-authority::new WebAssembly.Memory({ initial: 1 })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The bootstrap fixture owns its process instance, one-page staging memories and local observer imports; it does not instantiate the running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_bootstrap.cjs::instantiate::wasm-memory-authority::new WebAssembly.Memory({ initial: index(1), address: wide ? 'i64' : 'i32' })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The bootstrap fixture owns its process instance, one-page staging memories and local observer imports; it does not instantiate the running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_catalogs.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(load('./transit.wasm'))",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This import-free compiler-fixture helper has no linear memory; it owns only replay reference tables or constant-result/reference/trap thunks, never a running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_catalogs.mjs::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: index(4), address: wide ? 'i64' : 'i32' })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This compiler catalog fixture owns its four-page replay memory; its imported GC struct/global provider has no imports or linear memory.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_catalogs.mjs::bind::wasm-instance-authority::new WebAssembly.Instance(imported)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This compiler catalog fixture owns its four-page replay memory; its imported GC struct/global provider has no imports or linear memory.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_exception_codec.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(anyrefModule)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This import-free codec fixture has no linear memory; it exports only trapping reference-codec functions and owns no running-kernel state.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_exception_codec.mjs::instantiate::wasm-instance-authority::new WebAssembly.Instance(helperModule, { provider: { tag: provider.exports.test_tag, inner_tag: provider.exports.inner_tag, vector_tag: provider.exports.vector_tag, outer_tag: provider.exports.outer_tag, encode: provider.exports.__kandelo_fork_ref_encode_exnref, decode: provider.exports.__kandelo_fork_ref_decode_exnref, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This exception-codec fixture binds only locally created process memory, exception tags and codec exports; it receives no running-kernel memory or exports.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_exception_codec.mjs::instantiate::wasm-instance-authority::new WebAssembly.Instance(providerModule, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This exception-codec fixture binds only locally created process memory, exception tags and codec exports; it receives no running-kernel memory or exports.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_exception_codec.mjs::newMemory::wasm-instance-authority::new WebAssembly.Instance(memoryModule)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This exception-codec fixture binds only locally created process memory, exception tags and codec exports; it receives no running-kernel memory or exports.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_root_memory.cjs::instantiate::wasm-instance-authority::new WebAssembly.Instance(moduleUnderTest, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This compiler fixture owns fixed two-page shared process staging memory and local record callbacks; its channel global is a fixture scalar, not kernel authority.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_root_memory.cjs::instantiate::wasm-memory-authority::new WebAssembly.Memory({ initial: pointer(2), maximum: pointer(2), shared: true, address: wide ? 'i64' : 'i32' })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This compiler fixture owns fixed two-page shared process staging memory and local record callbacks; its channel global is a fixture scalar, not kernel authority.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_tables_mixed.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(load('./transit.wasm'))",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This import-free compiler-fixture helper has no linear memory; it owns only replay reference tables or constant-result/reference/trap thunks, never a running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_tables.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(load('./transit.wasm'))",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This import-free compiler-fixture helper has no linear memory; it owns only replay reference tables or constant-result/reference/trap thunks, never a running kernel.",
  },
  {
    key: "crates/fork-instrument/tests/fixtures/streaming_tables.mjs::<module>::wasm-memory-authority::new WebAssembly.Memory({ address: wide ? 'i64' : 'i32', initial: wide ? 2n : 2, maximum: wide ? 2n : 2, shared })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This table-replay fixture owns fixed two-page process staging memory, shared only according to its test parameter; it receives no kernel memory.",
  },
  {
    key: "scripts/check-fork-memory-artifact.ts::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: 256, maximum: 65_536, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone Node artifact validator creates its own shared process memory; its 4 GiB declared ceiling is not browser-budget approval and the fork import is a constant-returning stub.",
  },
];
