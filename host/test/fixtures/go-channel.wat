;; A program that makes its system calls as Kandelo's Go does: it does not
;; import env.__channel_base, but reads its channel's address from its memory,
;; at the address that __tls_base holds. The test puts in the numbers.
(module
  (import "env" "memory" (memory 1 1024 shared))
  (import "SUBMIT_MODULE" "SUBMIT_IMPORT" (func $submit (param i32 i32 i32) (result i32)))
  (type $entry (func (param i32) (result i32)))
  (table (export "__indirect_function_table") 1 funcref)
  (global (export "__tls_base") i32 (i32.const 1024))
  (global (export "__heap_base") i32 (i32.const 65536))
  (func (export "__abi_version") (result i32) i32.const ABI)
  (func (export "_start")
    (local $channel i32)
    (local.set $channel (i32.load (i32.const 1024)))
    (if (i32.eqz (local.get $channel)) (then unreachable))
    (i32.store offset=SYSCALL (local.get $channel) (i32.const EXIT_GROUP))
    (i64.store offset=ARGS (local.get $channel) (i64.const 42))
    (drop (call $submit (local.get $channel) (i32.const 0) (i32.const 0)))))
