;; Per-frame cost of unwinding D frames: (a) propagate a private tag with a
;; catch, save, rethrow in every frame (today's capture transport), versus
;; (b) a state flag checked after each call, saving and returning (return-based).
(module
  (memory (export "memory") 256)
  (tag $U)
  (global $state (mut i32) (i32.const 0))
  (global $sp (mut i32) (i32.const 0))
  ;; (a) exception-based
  (func $ex (param $n i32) (result i32)
    (block $caught
      (try_table (catch $U $caught)
        (if (i32.eqz (local.get $n)) (then (throw $U)))
        (return (i32.add (call $ex (i32.sub (local.get $n) (i32.const 1))) (local.get $n))))
      unreachable)
    ;; save this frame, keep unwinding
    (i32.store (global.get $sp) (local.get $n))
    (global.set $sp (i32.add (global.get $sp) (i32.const 4)))
    (throw $U))
  (func (export "unwind_ex") (param $d i32) (result i32)
    (global.set $sp (i32.const 0))
    (block $done
      (try_table (catch $U $done) (drop (call $ex (local.get $d)))))
    (global.get $sp))
  ;; (b) return-based
  (func $rt (param $n i32) (result i32) (local $r i32)
    (if (i32.eqz (local.get $n)) (then (global.set $state (i32.const 1)) (return (i32.const 0))))
    (local.set $r (call $rt (i32.sub (local.get $n) (i32.const 1))))
    (if (global.get $state)
      (then
        (i32.store (global.get $sp) (local.get $n))
        (global.set $sp (i32.add (global.get $sp) (i32.const 4)))
        (return (i32.const 0))))
    (i32.add (local.get $r) (local.get $n)))
  (func (export "unwind_rt") (param $d i32) (result i32)
    (global.set $sp (i32.const 0)) (global.set $state (i32.const 0))
    (drop (call $rt (local.get $d)))
    (global.set $state (i32.const 0))
    (global.get $sp))
  ;; (c) one throw through D frames without catching (Phase 1's per-segment exception cost)
  (func $plainthrow (param $n i32) (result i32)
    (if (i32.eqz (local.get $n)) (then (throw $U)))
    (i32.add (call $plainthrow (i32.sub (local.get $n) (i32.const 1))) (local.get $n)))
  (func (export "unwind_one") (param $d i32) (result i32)
    (block $done (try_table (catch $U $done) (drop (call $plainthrow (local.get $d)))))
    (i32.const 0))
)
