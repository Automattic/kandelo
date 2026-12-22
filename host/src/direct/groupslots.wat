;; WHY WebAssembly text: a grouped process's guest addresses are virtual, and
;; JavaScript translates them through the group's page tables
;; (GroupProcessAddressSpace, as the kernel Worker's own host_proc_* imports
;; do). The kernel instance reaches host_proc_* through procslots.wat's
;; funcref table, which holds only Wasm functions. This module wraps the
;; three JavaScript translators as Wasm functions for that table; the host
;; embeds its assembled bytes in direct-kernel-instance.ts.
(module
  (type $proc (func (param i32 i64 i32 i32) (result i32)))
  (import "j" "read" (func $read (type $proc)))
  (import "j" "write" (func $write (type $proc)))
  (import "j" "validate" (func $validate (type $proc)))
  (func (export "host_proc_read_bytes") (type $proc)
    (call $read (local.get 0) (local.get 1) (local.get 2) (local.get 3)))
  (func (export "host_proc_write_bytes") (type $proc)
    (call $write (local.get 0) (local.get 1) (local.get 2) (local.get 3)))
  (func (export "host_proc_validate_range") (type $proc)
    (call $validate (local.get 0) (local.get 1) (local.get 2) (local.get 3))))
