;; The module in repro.html. Assemble with Binaryen:
;;   wasm-as --enable-threads --enable-bulk-memory probe.wat -o probe.wasm
;; Word 0 is the address another thread publishes (0 = none yet), word 4 says
;; that a function is waiting for it, and word 8 keeps the size it read.
(module
  (import "env" "memory" (memory 1 65536 shared))
  (func (export "fill") (local $p i32)
    (i32.store (i32.const 8) (memory.size))
    (i32.atomic.store (i32.const 4) (i32.const 1))
    (loop $wait (br_if $wait (i32.eqz (local.tee $p (i32.atomic.load (i32.const 0))))))
    (memory.fill (local.get $p) (i32.const 1) (i32.const 4096)))
  (func (export "copy") (local $p i32)
    (i32.store (i32.const 8) (memory.size))
    (i32.atomic.store (i32.const 4) (i32.const 1))
    (loop $wait (br_if $wait (i32.eqz (local.tee $p (i32.atomic.load (i32.const 0))))))
    (memory.copy (local.get $p) (i32.const 16384) (i32.const 4096)))
  (func (export "size") (result i32)
    (i32.store (i32.const 8) (memory.size))
    (i32.atomic.store (i32.const 4) (i32.const 1))
    (loop $wait (br_if $wait (i32.eqz (i32.atomic.load (i32.const 0)))))
    (memory.size))
  ;; The control: fill without the earlier memory.size.
  (func (export "fillOnly") (local $p i32)
    (i32.atomic.store (i32.const 4) (i32.const 1))
    (loop $wait (br_if $wait (i32.eqz (local.tee $p (i32.atomic.load (i32.const 0))))))
    (memory.fill (local.get $p) (i32.const 1) (i32.const 4096))))
