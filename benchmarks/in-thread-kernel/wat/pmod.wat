;; "Process" module: its own memory only; imports the kernel entry as a function.
(module
  (import "proc" "memory" (memory 1 65536 shared))
  (import "kernel" "getpid" (func $getpid (result i64)))
  (import "kernel" "copy" (func $copy (param i32 i32) (result i64)))
  (func (export "loop_getpid") (param $n i32) (result i64)
    (local $acc i64)
    (block $d (loop $l
      (br_if $d (i32.eqz (local.get $n)))
      (local.set $acc (i64.add (local.get $acc) (call $getpid)))
      (local.set $n (i32.sub (local.get $n) (i32.const 1)))
      (br $l)))
    (local.get $acc))
  (func (export "loop_copy") (param $n i32) (result i64)
    (local $acc i64)
    (block $d (loop $l
      (br_if $d (i32.eqz (local.get $n)))
      (local.set $acc (i64.add (local.get $acc) (call $copy (i32.const 1024) (i32.const 2048))))
      (local.set $n (i32.sub (local.get $n) (i32.const 1)))
      (br $l)))
    (local.get $acc)))
