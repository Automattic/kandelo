;; Segmented-stack prototype, phase 1: fork and exceptions across segments.
;; Scratch/prep code. WHY WAT: the prototype is hand-written instrumentation;
;; it needs exact control over frames, try_table regions and call sites.
;;
;; Workload (uninstrumented semantics, see $w_plain):
;;   w(n):
;;     r = (n == 0) ? leaf() : w(n-1)        ; site 1, inside try_table when n == C
;;         leaf(): mode 0 -> 0; mode 1 -> throw $E(0x1234); mode 2 -> host_throw()
;;         catch $E(p) at n == C -> r = p ^ 0x5a5a
;;     if n == F: r += fork() * 7            ; site 2
;;     return r * 31 + n
;;
;; Unified design under test: one save stack and one frame format for both
;; segment switches and fork.
;; - Segment switch: a call past the budget is refused; every live activation
;;   in the segment saves (n, site, r) and returns; the trampoline runs the
;;   refused call fresh, then rewinds saved segments as values come back.
;; - Fork: the forking activation saves itself at site 2 and unwinds the live
;;   segment exactly like a segment switch. The whole logical stack is then in
;;   linear memory, the trampoline snapshots every mutable scalar global (as
;;   Kandelo's wpk_fork_unwind_begin does), and calls host_fork. Parent and
;;   child each resume by rewinding the top segment with fork's result.
;; - Exceptions: the trampoline catches anything escaping a segment with
;;   catch_all_ref, then rewinds the next saved segment in "throw" mode: the
;;   innermost restored activation executes throw_ref inside its own
;;   try_table region, so handlers held by saved activations run.
;;
;; Frame (12 bytes): n, site (1 or 2), r.  Segment record: frames..., base.

(module
  (import "env" "host_fork" (func $host_fork (result i32)))
  (import "env" "host_throw" (func $host_throw))
  (import "env" "fork_plain" (func $fork_plain (result i32)))
  (memory (export "memory") 2 65536)
  (tag $E (export "E") (param i32))

  ;; mutable scalar globals (all snapshotted at fork)
  (global $state     (mut i32) (i32.const 0))   ;; 0 normal, 1 unwinding, 2 rewinding
  (global $depth     (mut i32) (i32.const 0))
  (global $budget    (mut i32) (i32.const 0))
  (global $sp        (mut i32) (i32.const 0))
  (global $seg_base  (mut i32) (i32.const 0))
  (global $pending   (mut i32) (i32.const 0))
  (global $delivered (mut i32) (i32.const 0))
  (global $dmode     (mut i32) (i32.const 0))   ;; rewind delivery: 0 value, 1 throw $exn
  (global $reason    (mut i32) (i32.const 0))   ;; unwind reason: 1 budget, 2 fork
  (global $nsaved    (mut i32) (i32.const 0))   ;; saved segments
  (global $segments  (mut i32) (i32.const 0))
  (global $rewinds   (mut i32) (i32.const 0))
  (global $max_sp    (mut i32) (i32.const 0))
  (global $fork_at   (mut i32) (i32.const -1))
  (global $catch_at  (mut i32) (i32.const -1))
  (global $leaf_mode (mut i32) (i32.const 0))
  ;; reference global: exception in flight between segments
  (global $exn (mut exnref) (ref.null exn))

  ;; ------------------------------------------------------------ reference
  (func $plain_site (param $n i32) (result i32)
    (if (i32.eqz (local.get $n))
      (then
        (if (i32.eq (global.get $leaf_mode) (i32.const 1)) (then (throw $E (i32.const 0x1234))))
        (if (i32.eq (global.get $leaf_mode) (i32.const 2)) (then (call $host_throw)))
        (return (i32.const 0))))
    (call $w_plain (i32.sub (local.get $n) (i32.const 1))))

  (func $w_plain (param $n i32) (result i32)
    (local $r i32)
    (if (i32.eq (local.get $n) (global.get $catch_at))
      (then
        (block $done
          (block $caught (result i32 exnref)
            (try_table (catch_ref $E $caught)
              (local.set $r (call $plain_site (local.get $n))))
            (br $done))
          (drop)
          (local.set $r (i32.xor (i32.const 0x5a5a))))
      )
      (else (local.set $r (call $plain_site (local.get $n)))))
    (if (i32.eq (local.get $n) (global.get $fork_at))
      (then (local.set $r (i32.add (local.get $r) (i32.mul (call $fork_plain) (i32.const 7))))))
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n)))

  (func (export "run_plain") (param $n i32) (param $fork_at i32) (param $catch_at i32) (param $mode i32) (result i32)
    (global.set $fork_at (local.get $fork_at))
    (global.set $catch_at (local.get $catch_at))
    (global.set $leaf_mode (local.get $mode))
    (call $w_plain (local.get $n)))

  ;; ------------------------------------------------------------ instrumented
  (func $push (param $n i32) (param $site i32) (param $r i32)
    (i32.store (global.get $sp) (local.get $n))
    (i32.store offset=4 (global.get $sp) (local.get $site))
    (i32.store offset=8 (global.get $sp) (local.get $r))
    (global.set $sp (i32.add (global.get $sp) (i32.const 12))))

  (func $w (param $n i32) (result i32)
    (local $r i32) (local $site i32) (local $restoring i32) (local $f i32)
    (local $mydepth i32) (local $e exnref)
    ;; ---- prologue
    (if (i32.eq (global.get $state) (i32.const 2))
      (then
        (global.set $sp (i32.sub (global.get $sp) (i32.const 12)))
        (local.set $n (i32.load (global.get $sp)))
        (local.set $site (i32.load offset=4 (global.get $sp)))
        (local.set $r (i32.load offset=8 (global.get $sp)))
        (local.set $restoring (i32.const 1)))
      (else
        (if (i32.ge_u (global.get $depth) (global.get $budget))
          (then
            (global.set $pending (local.get $n))
            (global.set $reason (i32.const 1))
            (global.set $state (i32.const 1))
            (return (i32.const 0))))
        (local.set $site (i32.const 1))))
    (local.set $mydepth (global.get $depth))
    (global.set $depth (i32.add (local.get $mydepth) (i32.const 1)))

    ;; ---- site 1 (skipped when resuming at the fork site)
    (if (i32.eq (local.get $site) (i32.const 1))
      (then
        (if (i32.eq (local.get $n) (global.get $catch_at))
          (then
            (block $done
              (block $caught (result i32 exnref)
                (try_table (catch_ref $E $caught)
                  ;; ===== SITE 1 (copy A: inside the handler's region)
                  (if (local.get $restoring)
                    (then
                      (if (i32.eq (global.get $sp) (global.get $seg_base))
                        (then
                          (global.set $state (i32.const 0))
                          (if (global.get $dmode)
                            (then
                              (local.set $e (global.get $exn))
                              (global.set $exn (ref.null exn))
                              (global.set $dmode (i32.const 0))
                              (throw_ref (local.get $e))))
                          (local.set $r (global.get $delivered)))
                        (else (local.set $r (call $w (i32.const 0))))))
                    (else
                      (if (i32.eqz (local.get $n))
                        (then
                          (if (i32.eq (global.get $leaf_mode) (i32.const 1)) (then (throw $E (i32.const 0x1234))))
                          (if (i32.eq (global.get $leaf_mode) (i32.const 2)) (then (call $host_throw)))
                          (local.set $r (i32.const 0)))
                        (else (local.set $r (call $w (i32.sub (local.get $n) (i32.const 1))))))))
                  ;; ===== end SITE 1
                )
                (br $done))
              ;; handler: (payload, exnref) on the stack
              (drop)
              ;; budget accounting: frames unwound by the throw never decremented $depth
              (global.set $depth (i32.add (local.get $mydepth) (i32.const 1)))
              (local.set $r (i32.xor (i32.const 0x5a5a)))))
          (else
            ;; ===== SITE 1 (copy B: no handler)
            (if (local.get $restoring)
              (then
                (if (i32.eq (global.get $sp) (global.get $seg_base))
                  (then
                    (global.set $state (i32.const 0))
                    (if (global.get $dmode)
                      (then
                        (local.set $e (global.get $exn))
                        (global.set $exn (ref.null exn))
                        (global.set $dmode (i32.const 0))
                        (throw_ref (local.get $e))))
                    (local.set $r (global.get $delivered)))
                  (else (local.set $r (call $w (i32.const 0))))))
              (else
                (if (i32.eqz (local.get $n))
                  (then
                    (if (i32.eq (global.get $leaf_mode) (i32.const 1)) (then (throw $E (i32.const 0x1234))))
                    (if (i32.eq (global.get $leaf_mode) (i32.const 2)) (then (call $host_throw)))
                    (local.set $r (i32.const 0)))
                  (else (local.set $r (call $w (i32.sub (local.get $n) (i32.const 1))))))))
            ;; ===== end SITE 1
          ))
        ;; unwind check after site 1
        (if (i32.eq (global.get $state) (i32.const 1))
          (then
            (call $push (local.get $n) (i32.const 1) (i32.const 0))
            (return (i32.const 0))))))

    ;; ---- site 2: fork
    (if (i32.eq (local.get $n) (global.get $fork_at))
      (then
        (if (i32.eq (local.get $site) (i32.const 2))
          (then
            ;; resumed at the fork site: must be the innermost saved activation
            (if (i32.ne (global.get $sp) (global.get $seg_base)) (then unreachable))
            (global.set $state (i32.const 0))
            (local.set $f (global.get $delivered)))
          (else
            ;; fork = unwind the live segment like a segment switch
            (call $push (local.get $n) (i32.const 2) (local.get $r))
            (global.set $reason (i32.const 2))
            (global.set $state (i32.const 1))
            (return (i32.const 0))))
        (local.set $r (i32.add (local.get $r) (i32.mul (local.get $f) (i32.const 7))))))

    (global.set $depth (local.get $mydepth))
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n)))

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

  ;; Snapshot / restore every mutable scalar global at address 16 (models
  ;; wpk_fork_unwind_begin / wpk_fork_rewind_begin).
  (func $snapshot
    (i32.store offset=16 (i32.const 0) (global.get $state))
    (i32.store offset=20 (i32.const 0) (global.get $depth))
    (i32.store offset=24 (i32.const 0) (global.get $budget))
    (i32.store offset=28 (i32.const 0) (global.get $sp))
    (i32.store offset=32 (i32.const 0) (global.get $seg_base))
    (i32.store offset=36 (i32.const 0) (global.get $pending))
    (i32.store offset=40 (i32.const 0) (global.get $delivered))
    (i32.store offset=44 (i32.const 0) (global.get $dmode))
    (i32.store offset=48 (i32.const 0) (global.get $reason))
    (i32.store offset=52 (i32.const 0) (global.get $nsaved))
    (i32.store offset=56 (i32.const 0) (global.get $segments))
    (i32.store offset=60 (i32.const 0) (global.get $rewinds))
    (i32.store offset=64 (i32.const 0) (global.get $max_sp))
    (i32.store offset=68 (i32.const 0) (global.get $fork_at))
    (i32.store offset=72 (i32.const 0) (global.get $catch_at))
    (i32.store offset=76 (i32.const 0) (global.get $leaf_mode)))

  (func $restore
    (global.set $state     (i32.load offset=16 (i32.const 0)))
    (global.set $depth     (i32.load offset=20 (i32.const 0)))
    (global.set $budget    (i32.load offset=24 (i32.const 0)))
    (global.set $sp        (i32.load offset=28 (i32.const 0)))
    (global.set $seg_base  (i32.load offset=32 (i32.const 0)))
    (global.set $pending   (i32.load offset=36 (i32.const 0)))
    (global.set $delivered (i32.load offset=40 (i32.const 0)))
    (global.set $dmode     (i32.load offset=44 (i32.const 0)))
    (global.set $reason    (i32.load offset=48 (i32.const 0)))
    (global.set $nsaved    (i32.load offset=52 (i32.const 0)))
    (global.set $segments  (i32.load offset=56 (i32.const 0)))
    (global.set $rewinds   (i32.load offset=60 (i32.const 0)))
    (global.set $max_sp    (i32.load offset=64 (i32.const 0)))
    (global.set $fork_at   (i32.load offset=68 (i32.const 0)))
    (global.set $catch_at  (i32.load offset=72 (i32.const 0)))
    (global.set $leaf_mode (i32.load offset=76 (i32.const 0))))

  ;; Trampoline. mode 0: run w(arg) on a fresh native stack.
  ;; mode 1: rewind the most recent saved segment, delivering $delivered
  ;; (dmode 0) or rethrowing $exn (dmode 1) at its innermost activation.
  (func $drive (param $arg i32) (param $mode i32) (result i32)
    (local $v i32) (local $base i32) (local $e exnref)
    (loop $L
      (call $ensure (i32.add (global.get $sp)
                             (i32.mul (i32.add (global.get $budget) (i32.const 2)) (i32.const 12))))
      (global.set $depth (i32.const 0))
      (block $next
        (block $threw (result exnref)
          (try_table (catch_all_ref $threw)
            (if (i32.eqz (local.get $mode))
              (then
                (local.set $base (global.get $sp))
                (local.set $v (call $w (local.get $arg))))
              (else
                (global.set $sp (i32.sub (global.get $sp) (i32.const 4)))
                (global.set $seg_base (i32.load (global.get $sp)))
                (global.set $nsaved (i32.sub (global.get $nsaved) (i32.const 1)))
                (global.set $rewinds (i32.add (global.get $rewinds) (i32.const 1)))
                (local.set $base (global.get $seg_base))
                (global.set $state (i32.const 2))
                (local.set $v (call $w (i32.const 0))))))
          (br $next))
        ;; an exception escaped the live segment
        (local.set $e)
        (global.set $state (i32.const 0))
        (if (i32.eqz (global.get $nsaved)) (then (throw_ref (local.get $e))))
        (global.set $exn (local.get $e))
        (global.set $dmode (i32.const 1))
        (local.set $mode (i32.const 1))
        (br $L))
      ;; the segment returned, normally or by unwinding
      (if (i32.eq (global.get $state) (i32.const 1))
        (then
          (i32.store (global.get $sp) (local.get $base))
          (global.set $sp (i32.add (global.get $sp) (i32.const 4)))
          (if (i32.gt_u (global.get $sp) (global.get $max_sp))
            (then (global.set $max_sp (global.get $sp))))
          (global.set $nsaved (i32.add (global.get $nsaved) (i32.const 1)))
          (global.set $segments (i32.add (global.get $segments) (i32.const 1)))
          (global.set $state (i32.const 0))
          (if (i32.eq (global.get $reason) (i32.const 2))
            (then
              ;; fork: the whole logical stack is now in linear memory
              (call $snapshot)
              (global.set $delivered (call $host_fork))
              (global.set $dmode (i32.const 0))
              (local.set $mode (i32.const 1))
              (br $L)))
          (local.set $arg (global.get $pending))
          (local.set $mode (i32.const 0))
          (br $L)))
      (if (i32.eqz (global.get $nsaved)) (then (return (local.get $v))))
      (global.set $delivered (local.get $v))
      (global.set $dmode (i32.const 0))
      (local.set $mode (i32.const 1))
      (br $L))
    (unreachable))

  (func (export "run") (param $n i32) (param $budget i32) (param $fork_at i32)
        (param $catch_at i32) (param $mode i32) (result i32)
    (global.set $budget (local.get $budget))
    (global.set $fork_at (local.get $fork_at))
    (global.set $catch_at (local.get $catch_at))
    (global.set $leaf_mode (local.get $mode))
    (global.set $sp (i32.const 65536))
    (global.set $max_sp (i32.const 65536))
    (global.set $nsaved (i32.const 0))
    (global.set $segments (i32.const 0))
    (global.set $rewinds (i32.const 0))
    (global.set $state (i32.const 0))
    (global.set $dmode (i32.const 0))
    (global.set $exn (ref.null exn))
    (call $drive (local.get $n) (i32.const 0)))

  ;; Fork child entry: restore the snapshot, then resume with fork() == ret.
  (func (export "resume_child") (param $ret i32) (result i32)
    (call $restore)
    (global.set $delivered (local.get $ret))
    (global.set $dmode (i32.const 0))
    (call $drive (i32.const 0) (i32.const 1)))

  ;; Negative control: a child that inherits memory and globals but knows
  ;; only the segment fork unwound (trampoline state outside the capture).
  (func (export "resume_child_lost") (param $ret i32) (result i32)
    (call $restore)
    (global.set $nsaved (i32.const 1))
    (global.set $delivered (local.get $ret))
    (global.set $dmode (i32.const 0))
    (call $drive (i32.const 0) (i32.const 1)))

  (func (export "stats_segments") (result i32) (global.get $segments))
  (func (export "stats_rewinds") (result i32) (global.get $rewinds))
  (func (export "stats_max_sp") (result i32) (global.get $max_sp))
  (func (export "stats_sp") (result i32) (global.get $sp))
  (func (export "stats_state") (result i32) (global.get $state))
  (func (export "stats_nsaved") (result i32) (global.get $nsaved))
  (func (export "stats_exn_null") (result i32) (ref.is_null (global.get $exn)))
)
