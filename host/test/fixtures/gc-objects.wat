;; A program that keeps two Wasm GC objects, each with the other, and ends with
;; what it finds in them. support/gc-program.ts gives it `fork` or not.
(module
  (import "env" "memory" (memory 1 16384 shared))
  (import "env" "__channel_base" (global $__channel_base (mut i32)))
  (import "kernel" "kernel_exit" (func $exit (param i32)))
  ;; FORK
  (type $box (struct (field $value i32) (field $other (mut (ref null $box)))))
  (type $boxes (array (mut (ref null $box))))
  (global $__stack_pointer (export "__stack_pointer") (mut i32) (i32.const 65536))
  (global $saved (mut (ref null $boxes)) (ref.null $boxes))
  (func (export "__abi_version") (result i32) (i32.const ABI))
  (func (export "_start")
    (local $box (ref null $box))
    (local.set $box (struct.new $box (i32.const 40) (ref.null $box)))
    (struct.set $box $other (local.get $box) (struct.new $box (i32.const 2) (local.get $box)))
    (global.set $saved (array.new $boxes (local.get $box) (i32.const 3)))
    (local.set $box (array.get $boxes (global.get $saved) (i32.const 2)))
    (call $exit
      (i32.add
        (struct.get $box $value (struct.get $box $other (local.get $box)))
        (struct.get $box $value
          (struct.get $box $other (struct.get $box $other (local.get $box))))))
    (unreachable)))
