;; WHY WebAssembly text: like bridge32.wat, this must be one Wasm module that
;; imports two memories (multi-memory), which neither Rust nor C can express.
;;
;; bridge32.wat's counterpart for a process in a shared-memory group. The
;; process's guest addresses are virtual, so every copy goes through the
;; group's page tables. This module does not read them itself: `live`,
;; `check` and `span` are the exports of the SDK access module, built from
;; crates/shared/src/group_access.rs, which the kernel Worker uses for the
;; same process. What is here is the copy loop between the two memories.
;;
;; Any fault, a page without the needed right included, is -EFAULT (14), and
;; none traps: these run while the caller may hold the kernel lock. A page that
;; the process may write but still shares with a fork relative is another
;; answer, -4096 (PROCESS_PAGE_SHARED): only the kernel Worker can give it a
;; page of its own, so it runs the call.
;; tools/xtask checks the base64 copy in direct-kernel-instance.ts and the
;; literal constants.
(module
  (type $proc (func (param i32 i64 i32 i32) (result i32)))
  (import "k" "memory" (memory $k 1 16384 shared))
  (import "g" "memory" (memory $g 0 65536 shared))
  (import "a" "live" (func $live (param i32 i32 i64 i64) (result i32)))
  (import "a" "check" (func $check (param i32 i32 i64 i64 i32) (result i32)))
  (import "a" "span" (func $span (param i32 i32 i64 i64 i32) (result i64)))
  (import "b" "pid" (global $self i32))
  (import "b" "root" (global $root i32))
  (import "b" "maximum" (global $maximum i32))
  (import "b" "replica" (global $replica i32))
  (import "b" "serial" (global $serial i64))
  (import "b" "generation" (global $generation i64))
  ;; Whether this is the bridge's own process, still running this image, and
  ;; a wasm32 address.
  (func $ready (param $pid i32) (param $addr i64) (result i32)
    (if (i32.ne (local.get $pid) (global.get $self)) (then (return (i32.const 0))))
    (if (i64.gt_u (local.get $addr) (i64.const 0xffffffff)) (then (return (i32.const 0))))
    (i32.eqz (call $live (global.get $root) (global.get $replica)
      (global.get $serial) (global.get $generation))))
  (func $within (param $at i32) (param $len i32) (param $pages i32) (result i32)
    (i64.le_u
      (i64.add (i64.extend_i32_u (local.get $at)) (i64.extend_i32_u (local.get $len)))
      (i64.shl (i64.extend_i32_u (local.get $pages)) (i64.const 16))))
  ;; What the kernel hears for a nonzero answer of `check`: SHARED is -6.
  (func $refusal (param $fault i32) (result i32)
    (select (i32.const -4096) (i32.const -14) (i32.eq (local.get $fault) (i32.const -6))))
  ;; Copy $len bytes between guest $addr and kernel $at. $rights is 1 to read
  ;; the guest and 2 to write it, as in a page-table entry.
  (func $copy (param $pid i32) (param $addr i64) (param $at i32) (param $len i32)
              (param $rights i32) (result i32)
    (local $found i64) (local $count i32) (local $physical i32)
    (local $fault i32)
    (if (i32.eqz (call $ready (local.get $pid) (local.get $addr))) (then (return (i32.const -14))))
    (if (i32.eqz (call $within (local.get $at) (local.get $len) (memory.size $k)))
      (then (return (i32.const -14))))
    ;; A span covers only pages it checked, so one that holds the whole
    ;; transfer needs no other check.
    (local.set $found (call $span (global.get $root) (global.get $maximum)
      (local.get $addr) (i64.extend_i32_u (local.get $len)) (local.get $rights)))
    ;; Otherwise (also an empty transfer, or a refused one) check all of it
    ;; before the first byte moves: a fault must leave nothing copied.
    (if (i32.or
          (i32.eqz (local.get $len))
          (i64.ne (i64.shr_u (local.get $found) (i64.const 32)) (i64.extend_i32_u (local.get $len))))
      (then
        (local.set $fault (call $check (global.get $root) (global.get $maximum)
          (local.get $addr) (i64.extend_i32_u (local.get $len)) (local.get $rights)))
        (if (local.get $fault) (then (return (call $refusal (local.get $fault)))))))
    (block $done
      (loop $next
        (br_if $done (i32.eqz (local.get $len)))
        (local.set $count (i32.wrap_i64 (i64.shr_u (local.get $found) (i64.const 32))))
        (local.set $physical (i32.wrap_i64 (local.get $found)))
        (if (i32.or
              (i32.eqz (local.get $count))
              (i32.eqz (call $within (local.get $physical) (local.get $count) (memory.size $g))))
          (then (return (i32.const -14))))
        (if (i32.eq (local.get $rights) (i32.const 1))
          (then (memory.copy $k $g (local.get $at) (local.get $physical) (local.get $count)))
          (else (memory.copy $g $k (local.get $physical) (local.get $at) (local.get $count))))
        (local.set $addr (i64.add (local.get $addr) (i64.extend_i32_u (local.get $count))))
        (local.set $at (i32.add (local.get $at) (local.get $count)))
        (local.set $len (i32.sub (local.get $len) (local.get $count)))
        (br_if $done (i32.eqz (local.get $len)))
        (local.set $found (call $span (global.get $root) (global.get $maximum)
          (local.get $addr) (i64.extend_i32_u (local.get $len)) (local.get $rights)))
        (br $next)))
    (i32.const 0))
  (func (export "host_proc_read_bytes") (type $proc)
    (call $copy (local.get 0) (local.get 1) (local.get 2) (local.get 3) (i32.const 1)))
  (func (export "host_proc_write_bytes") (type $proc)
    (call $copy (local.get 0) (local.get 1) (local.get 2) (local.get 3) (i32.const 2)))
  ;; (pid, address, length, access): access is 1 to read or 2 to write, the
  ;; values of the page rights; any other is -EINVAL (22).
  (func (export "host_proc_validate_range") (type $proc)
    (local $fault i32)
    (if (i32.gt_u (i32.sub (local.get 3) (i32.const 1)) (i32.const 1))
      (then (return (i32.const -22))))
    (if (i32.eqz (call $ready (local.get 0) (local.get 1))) (then (return (i32.const -14))))
    (local.set $fault (call $check (global.get $root) (global.get $maximum)
      (local.get 1) (i64.extend_i32_u (local.get 2)) (local.get 3)))
    (if (local.get $fault) (then (return (call $refusal (local.get $fault)))))
    (i32.const 0)))
