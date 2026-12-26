;; WHY WebAssembly text: the syscall submit module's `direct` import must be a
;; Wasm function whose target the host can change after the module is
;; instantiated (lazy attach), with no JavaScript on the fast path. A one-slot
;; funcref table does that; neither Rust nor C can build this module.
;;
;; Slot 0 starts as the host's JavaScript attach function (imported as
;; h.first). After the process Worker attaches its kernel instance it stores
;; the kernel's kernel_direct_syscall export in slot 0, and every later call
;; is Wasm to Wasm. This module lives outside the program, so fork
;; instrumentation never sees the indirect call.
(module
  (type $sys (func (param i64) (result i32)))
  (import "h" "first" (func $first (type $sys)))
  (table $t (export "table") 1 1 funcref)
  (elem (table $t) (i32.const 0) func $first)
  (func (export "call") (type $sys)
    (call_indirect $t (type $sys) (local.get 0) (i32.const 0))))
