;; WHY WebAssembly text: a kernel instance must import its host_proc_*
;; functions when it is instantiated, but a spare Worker instantiates it
;; before it knows the process whose memory those functions reach. These
;; exports forward, Wasm to Wasm, through a three-slot funcref table that the
;; host fills with that process's bridge32 exports when the Worker attaches.
;; Neither Rust nor C can build this module.
;;
;; All three share one signature: (pid, guest address, kernel address or
;; access, length) -> 0 or a negated errno. Slots 0, 1 and 2 hold read,
;; write and validate. An empty slot traps, but no kernel code runs in the
;; instance before attach fills all three.
;; tools/xtask checks the base64 copy in direct-kernel-instance.ts.
(module
  (type $proc (func (param i32 i64 i32 i32) (result i32)))
  (table $t (export "table") 3 3 funcref)
  (func (export "host_proc_read_bytes") (type $proc)
    (call_indirect $t (type $proc)
      (local.get 0) (local.get 1) (local.get 2) (local.get 3) (i32.const 0)))
  (func (export "host_proc_write_bytes") (type $proc)
    (call_indirect $t (type $proc)
      (local.get 0) (local.get 1) (local.get 2) (local.get 3) (i32.const 1)))
  (func (export "host_proc_validate_range") (type $proc)
    (call_indirect $t (type $proc)
      (local.get 0) (local.get 1) (local.get 2) (local.get 3) (i32.const 2))))
