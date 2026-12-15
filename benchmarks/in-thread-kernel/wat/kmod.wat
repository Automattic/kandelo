;; "Kernel" module: imports the shared kernel memory and (multi-memory) the
;; caller's process memory. Lock word at kmem[0] (0 free, 1 held, 2 held+waiters).
;; current-task word at kmem[64]; "pid" table at kmem[128].
(module
  (import "env" "memory" (memory $k 1 16384 shared))
  (import "proc" "memory" (memory $p 1 65536 shared))
  (global $tid (mut i32) (i32.const 0))
  (func $lock
    (local $c i32) (local $spins i32)
    (if (i32.eqz (i32.atomic.rmw.cmpxchg $k (i32.const 0) (i32.const 0) (i32.const 1)))
      (then (return)))
    ;; adaptive: spin a bounded number of times while the holder runs
    (local.set $spins (i32.const 100))
    (block $done
      (loop $spin
        (br_if $done (i32.eqz (local.get $spins)))
        (if (i32.eqz (i32.atomic.load $k (i32.const 0)))
          (then
            (if (i32.eqz (i32.atomic.rmw.cmpxchg $k (i32.const 0) (i32.const 0) (i32.const 1)))
              (then (return)))))
        (local.set $spins (i32.sub (local.get $spins) (i32.const 1)))
        (br $spin)))
    ;; slow path: mark contended and sleep (Drepper futex mutex #2)
    (loop $sleep
      (if (i32.eqz (i32.atomic.rmw.xchg $k (i32.const 0) (i32.const 2)))
        (then (return)))
      (drop (memory.atomic.wait32 $k (i32.const 0) (i32.const 2) (i64.const -1)))
      (br $sleep)))
  (func $unlock
    (if (i32.ne (i32.atomic.rmw.sub $k (i32.const 0) (i32.const 1)) (i32.const 1))
      (then
        (i32.atomic.store $k (i32.const 0) (i32.const 0))
        (drop (memory.atomic.notify $k (i32.const 0) (i32.const 1))))))
  (func (export "set_tid") (param i32) (global.set $tid (local.get 0)))
  ;; getpid-like: lock, set current task, read pid table, unlock
  (func (export "getpid_locked") (result i64)
    (local $r i32)
    (call $lock)
    (i32.store $k (i32.const 64) (global.get $tid))
    (local.set $r (i32.load $k (i32.add (i32.const 128) (i32.shl (i32.and (global.get $tid) (i32.const 255)) (i32.const 2)))))
    (call $unlock)
    (i64.extend_i32_u (local.get $r)))
  (func (export "getpid_nolock") (result i64)
    (i64.extend_i32_u (i32.load $k (i32.add (i32.const 128) (i32.shl (i32.and (global.get $tid) (i32.const 255)) (i32.const 2))))))
  ;; stat-like: lock, copy a 64-byte "path" in from process memory, copy 144
  ;; bytes of "stat" out to process memory, unlock.
  (func (export "copy_locked") (param $src i32) (param $dst i32) (result i64)
    (call $lock)
    (memory.copy $k $p (i32.const 4096) (local.get $src) (i32.const 64))
    (memory.copy $p $k (local.get $dst) (i32.const 8192) (i32.const 144))
    (call $unlock)
    (i64.const 0))
  (func (export "noop") (result i64) (i64.const 0)))
