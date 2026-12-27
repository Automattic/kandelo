;; What repro.html runs, assembled in it: `wasm-tools parse probe.wat | base64`.
(module
  (import "env" "memory" (memory 1 65536 shared))
  (func (export "size") (result i32) (memory.size))
  (func (export "store") (param i32) (i32.store8 (local.get 0) (i32.const 1)))
  (func (export "fill") (param i32 i32) (memory.fill (local.get 0) (i32.const 0) (local.get 1))))
