;; WHY WebAssembly text: this module calls through funcref tables that the
;; host fills after it is instantiated, which neither Rust nor C can express
;; without a linear memory of their own.
;;
;; The syscall submit import of a grouped Worker that has an in-thread
;; kernel: what crates/syscall-submit does for an ordinary process, where the
;; channel address is virtual. It runs an offered syscall in-thread with no
;; JavaScript, and hands every other request to the host's channel submit.
;;
;; It takes the place of the host's import guard
;; (host/src/memory-group-import-guard.ts) for this one import, so it polls
;; the replica's checkpoint before the call and again before the program
;; continues. The checkpoint acknowledges a pause, and traps once the kernel
;; stopped the replica. The two host functions it calls keep that guard.
;;
;; `load` is an export of the SDK access module, built from
;; crates/shared/src/group_access.rs.
;; tools/xtask checks the base64 copy in host/src/syscall-submit.ts and the
;; literal constants.
(module
  (type $submit (func (param i32 i32 i32) (result i32)))
  (type $checkpoint (func (param i32 i32)))
  (type $entry (func (param i64) (result i32)))
  (import "a" "load" (func $load (param i32 i32 i32 i32) (result i64)))
  (import "h" "channel" (func $channel (type $submit)))
  (import "h" "exited" (func $exited (param i32)))
  (import "b" "root" (global $root i32))
  (import "b" "maximum" (global $maximum i32))
  (import "b" "replica" (global $replica i32))
  ;; The program's own __vm_checkpoint, while the Worker is bound to it.
  (table $checkpoints (export "checkpoint") 1 1 funcref)
  ;; Slot n holds the in-thread kernel's entry when syscall n is offered to
  ;; it, and `declined` when it is not. The host sizes and fills it.
  (table $entries (export "entries") 0 funcref)
  (func (export "declined") (type $entry) (i32.const 1)) ;; DIRECT_FALLBACK
  (func $poll
    (call_indirect $checkpoints (type $checkpoint)
      (global.get $root) (global.get $replica) (i32.const 0)))
  (func (export "submit") (type $submit)
    (local $number i64) (local $answer i32)
    (call $poll)
    (block $over_channel
      ;; Version 1 and 2 define no flags; the channel submit refuses them.
      (br_if $over_channel (i32.or (local.get 1) (local.get 2)))
      ;; The syscall number, at offset 4 of the channel. A fault is negative,
      ;; so it is above every table size; the channel submit then reports it.
      (local.set $number (call $load (global.get $root) (global.get $maximum)
        (i32.add (local.get 0) (i32.const 4)) (i32.const 1)))
      (br_if $over_channel
        (i64.ge_u (local.get $number) (i64.extend_i32_u (table.size $entries))))
      (local.set $answer (call_indirect $entries (type $entry)
        (i64.extend_i32_u (local.get 0)) (i32.wrap_i64 (local.get $number))))
      (if (i32.eqz (local.get $answer)) ;; DIRECT_DONE
        (then (call $poll) (return (i32.const 0))))
      (if (i32.eq (local.get $answer) (i32.const 2)) ;; DIRECT_EXITED
        (then (call $exited (local.get 0)) (unreachable))))
    ;; The host functions run behind the import guard, which polls after them.
    (call $channel (local.get 0) (local.get 1) (local.get 2))))
