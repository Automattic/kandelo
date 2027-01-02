(module
  (import "h" "fork" (func $fork (param i32) (result i32)))
  (import "h" "callback" (func $callback (param i32) (result i32)))
  (import "env" "memory" (memory @WIDTH@ 4))
  (export "callback" (func $callback))
  (global $function (export "function") (mut funcref) (ref.null func))
  (global $starts (export "starts") (mut i32) (i32.const 0))
  (elem declare func $source_function)
  (func $source_function (export "source_function") (result i32) i32.const 42)
  (func (export "checkpoint") (result i32)
    (local $held funcref)
    ref.func $source_function local.set $held
    ref.func $callback global.set $function
    i32.const 3 call $fork drop
    local.get $held ref.cast (ref $answer) call_ref $answer i32.const 42 i32.eq)
  (type $answer (func (result i32)))
  (func $start global.get $starts i32.const 1 i32.add global.set $starts)
  (export "__wasm_init_memory" (func $start)))
