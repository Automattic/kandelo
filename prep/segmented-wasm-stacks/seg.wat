;; Segmented-stack prototype (scratch, not repo code).
;; WHY WAT: the prototype *is* hand-written instrumentation; it needs exact
;; control over Wasm frames, locals, and call sites.
;;
;; Workload: rec(0) = 0; rec(n) = rec(n-1) * 31 + n   (i32 wrapping).
;; Non-tail: the call result is consumed after the call returns, and `n`
;; must survive across the call.
;;
;; $plain : uninstrumented baseline.
;; $seg   : same function with a frame-count budget. When a call would exceed
;;          the budget, the refused call's argument is recorded and every live
;;          activation in this native segment saves its locals to linear
;;          memory and returns (unwind). The trampoline ($run) runs the
;;          refused call on a fresh native stack. When that returns, the
;;          trampoline re-enters the most recent saved segment (rewind),
;;          delivers the value to the innermost saved activation, and the
;;          segment's activations finish natively.
;;
;; Save stack layout (grows up from SAVE_BASE), per segment:
;;   [ n_innermost, ..., n_outermost, segment_base ]

(module
  (memory (export "memory") 2 65536)

  (global $state     (mut i32) (i32.const 0))   ;; 0 normal, 1 unwinding, 2 rewinding
  (global $depth     (mut i32) (i32.const 0))   ;; live $seg frames on this native segment
  (global $budget    (mut i32) (i32.const 0))
  (global $sp        (mut i32) (i32.const 0))   ;; save-stack top (bytes)
  (global $seg_base  (mut i32) (i32.const 0))   ;; base of segment being rewound
  (global $pending   (mut i32) (i32.const 0))   ;; argument of the refused call
  (global $delivered (mut i32) (i32.const 0))   ;; result handed to innermost saved frame
  (global $segments  (mut i32) (i32.const 0))   ;; number of unwinds (segment boundaries)
  (global $rewinds   (mut i32) (i32.const 0))
  (global $max_sp    (mut i32) (i32.const 0))

  (func $plain (export "plain") (param $n i32) (result i32)
    (if (result i32) (i32.eqz (local.get $n))
      (then (i32.const 0))
      (else
        (i32.add
          (i32.mul (call $plain (i32.sub (local.get $n) (i32.const 1))) (i32.const 31))
          (local.get $n)))))

  (func $seg (param $n i32) (result i32)
    (local $r i32)
    (block $after_call
      ;; ---- rewind entry: restore this activation and resume at the call site
      (if (i32.eq (global.get $state) (i32.const 2))
        (then
          (global.set $sp (i32.sub (global.get $sp) (i32.const 4)))
          (local.set $n (i32.load (global.get $sp)))
          (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
          (if (i32.eq (global.get $sp) (global.get $seg_base))
            (then
              ;; innermost saved activation: its refused call has completed
              (global.set $state (i32.const 0))
              (local.set $r (global.get $delivered)))
            (else
              ;; re-enter the next saved (inner) activation
              (local.set $r (call $seg (i32.const 0)))))
          (br $after_call)))
      ;; ---- normal entry: stack-budget check
      (if (i32.ge_u (global.get $depth) (global.get $budget))
        (then
          (global.set $pending (local.get $n))
          (global.set $state (i32.const 1))
          (return (i32.const 0))))
      (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
      (if (i32.eqz (local.get $n))
        (then
          (global.set $depth (i32.sub (global.get $depth) (i32.const 1)))
          (return (i32.const 0))))
      (local.set $r (call $seg (i32.sub (local.get $n) (i32.const 1)))))
    ;; ---- after the call: unwind check
    (if (i32.eq (global.get $state) (i32.const 1))
      (then
        (i32.store (global.get $sp) (local.get $n))
        (global.set $sp (i32.add (global.get $sp) (i32.const 4)))
        (return (i32.const 0))))
    (global.set $depth (i32.sub (global.get $depth) (i32.const 1)))
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n)))

  ;; Grow memory so `need` bytes are addressable.
  (func $ensure (param $need i32)
    (local $have i32)
    (local.set $have (i32.shl (memory.size) (i32.const 16)))
    (if (i32.gt_u (local.get $need) (local.get $have))
      (then
        (if (i32.eq
              (memory.grow
                (i32.add
                  (i32.shr_u (i32.sub (local.get $need) (local.get $have)) (i32.const 16))
                  (i32.const 16)))
              (i32.const -1))
          (then unreachable)))))

  ;; Trampoline: runs fresh segments and rewinds saved ones until the
  ;; outermost call has returned.
  (func $run (export "run") (param $n i32) (param $budget i32) (result i32)
    (local $v i32) (local $nsaved i32) (local $base i32) (local $arg i32) (local $mode i32)
    (global.set $budget (local.get $budget))
    (global.set $sp (i32.const 65536))
    (global.set $max_sp (i32.const 65536))
    (global.set $segments (i32.const 0))
    (global.set $rewinds (i32.const 0))
    (global.set $state (i32.const 0))
    (local.set $arg (local.get $n))
    (loop $L
      (call $ensure (i32.add (global.get $sp)
                             (i32.shl (i32.add (local.get $budget) (i32.const 2)) (i32.const 2))))
      (global.set $depth (i32.const 0))
      (if (i32.eqz (local.get $mode))
        (then
          (local.set $base (global.get $sp))
          (local.set $v (call $seg (local.get $arg))))
        (else
          (local.set $base (global.get $seg_base))
          (local.set $v (call $seg (i32.const 0)))))
      (if (i32.eq (global.get $state) (i32.const 1))
        (then
          ;; a segment was saved: record its base, then run the refused call fresh
          (i32.store (global.get $sp) (local.get $base))
          (global.set $sp (i32.add (global.get $sp) (i32.const 4)))
          (if (i32.gt_u (global.get $sp) (global.get $max_sp))
            (then (global.set $max_sp (global.get $sp))))
          (local.set $nsaved (i32.add (local.get $nsaved) (i32.const 1)))
          (global.set $segments (i32.add (global.get $segments) (i32.const 1)))
          (local.set $arg (global.get $pending))
          (global.set $state (i32.const 0))
          (local.set $mode (i32.const 0))
          (br $L)))
      (if (i32.eqz (local.get $nsaved))
        (then (return (local.get $v))))
      ;; resume the most recent saved segment with the value just computed
      (global.set $sp (i32.sub (global.get $sp) (i32.const 4)))
      (global.set $seg_base (i32.load (global.get $sp)))
      (local.set $nsaved (i32.sub (local.get $nsaved) (i32.const 1)))
      (global.set $rewinds (i32.add (global.get $rewinds) (i32.const 1)))
      (global.set $delivered (local.get $v))
      (global.set $state (i32.const 2))
      (local.set $mode (i32.const 1))
      (br $L))
    unreachable)

  ;; Benchmarks: `iters` calls of depth `depth`, accumulated so results are used.
  (func (export "bench_plain") (param $depth i32) (param $iters i32) (result i32)
    (local $acc i32) (local $i i32)
    (loop $L
      (local.set $acc (i32.xor (i32.add (local.get $acc) (local.get $i))
                               (call $plain (local.get $depth))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $L (i32.lt_u (local.get $i) (local.get $iters))))
    (local.get $acc))

  ;; Calls $seg directly (no trampoline); traps if the budget ever triggers,
  ;; so this measures only the within-one-segment fast path.
  (func (export "bench_seg") (param $depth i32) (param $iters i32) (param $budget i32) (result i32)
    (local $acc i32) (local $i i32)
    (global.set $budget (local.get $budget))
    (global.set $state (i32.const 0))
    (global.set $sp (i32.const 65536))
    (loop $L
      (global.set $depth (i32.const 0))
      (local.set $acc (i32.xor (i32.add (local.get $acc) (local.get $i))
                               (call $seg (local.get $depth))))
      (if (global.get $state) (then unreachable))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $L (i32.lt_u (local.get $i) (local.get $iters))))
    (local.get $acc))

  (func (export "stats_segments") (result i32) (global.get $segments))
  (func (export "stats_rewinds") (result i32) (global.get $rewinds))
  (func (export "stats_max_sp") (result i32) (global.get $max_sp))
  (func (export "stats_sp") (result i32) (global.get $sp))
  (func (export "stats_state") (result i32) (global.get $state))
)
