;; Spike process module: its own memory only. Channel at 4096 (header 72
;; bytes, data after). Calls the kernel's direct entry as a plain import.
(module
  (import "p" "memory" (memory 1 65536 shared))
  (import "kernel" "syscall" (func $sys (param i64) (result i32)))
  (func (export "loop") (param $nr i32) (param $n i32) (result i64)
    (local $acc i64) (local $r i32)
    (block $d (loop $l
      (br_if $d (i32.eqz (local.get $n)))
      (i32.store (i32.const 4100) (local.get $nr))   ;; CH_SYSCALL
      (i32.store (i32.const 4164) (i32.const 0))      ;; CH_REQUEST_FLAGS
      (local.set $r (call $sys (i64.const 4096)))
      (if (local.get $r) (then (return (i64.sub (i64.const -1000) (i64.extend_i32_s (local.get $r))))))
      (local.set $acc (i64.add (local.get $acc) (i64.load (i32.const 4152))))  ;; CH_RETURN
      (local.set $n (i32.sub (local.get $n) (i32.const 1)))
      (br $l)))
    (local.get $acc))
  ;; Ignore the result: times the entry + header copy for a syscall the
  ;; direct entry refuses (falls back before taking the lock).
  (func (export "loop_any") (param $nr i32) (param $n i32) (result i32)
    (local $acc i32)
    (block $d (loop $l
      (br_if $d (i32.eqz (local.get $n)))
      (i32.store (i32.const 4100) (local.get $nr))
      (i32.store (i32.const 4164) (i32.const 0))
      (local.set $acc (i32.add (local.get $acc) (call $sys (i64.const 4096))))
      (local.set $n (i32.sub (local.get $n) (i32.const 1)))
      (br $l)))
    (local.get $acc)))
