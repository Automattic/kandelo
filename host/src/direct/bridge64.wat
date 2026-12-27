;; WHY WebAssembly text: this must be a Wasm module that imports two
;; memories (multi-memory), which neither Rust nor C can express. The host
;; embeds its assembled bytes in direct-kernel-instance.ts.
;; bridge32.wat's counterpart for a wasm64 process: guest addresses stay 64
;; bits wide.
(module
  (import "k" "memory" (memory $k 1 16384 shared))
  (import "p" "memory" (memory $p i64 0 65536 shared))
  (import "b" "pid" (global $self i32))
  (func $inrange (param $addr i64) (param $len i32) (result i32)
    (local $size i64)
    (local.set $size (i64.shl (memory.size $p) (i64.const 16)))
    (i32.and
      (i64.le_u (local.get $addr) (local.get $size))
      (i64.le_u (i64.extend_i32_u (local.get $len)) (i64.sub (local.get $size) (local.get $addr)))))
  (func (export "host_proc_read_bytes") (param $pid i32) (param $addr i64) (param $dst i32) (param $len i32) (result i32)
    (if (i32.ne (local.get $pid) (global.get $self)) (then (return (i32.const -14))))
    (if (i32.eqz (call $inrange (local.get $addr) (local.get $len))) (then (return (i32.const -14))))
    (memory.copy $k $p (local.get $dst) (local.get $addr) (local.get $len))
    (i32.const 0))
  (func (export "host_proc_write_bytes") (param $pid i32) (param $addr i64) (param $src i32) (param $len i32) (result i32)
    (if (i32.ne (local.get $pid) (global.get $self)) (then (return (i32.const -14))))
    (if (i32.eqz (call $inrange (local.get $addr) (local.get $len))) (then (return (i32.const -14))))
    (memory.copy $p $k (local.get $addr) (local.get $src) (local.get $len))
    (i32.const 0))
  (func (export "host_proc_validate_range") (param $pid i32) (param $addr i64) (param $len i32) (param $access i32) (result i32)
    (if (i32.ne (local.get $pid) (global.get $self)) (then (return (i32.const -14))))
    (if (i32.eqz (call $inrange (local.get $addr) (local.get $len))) (then (return (i32.const -14))))
    (i32.const 0)))
