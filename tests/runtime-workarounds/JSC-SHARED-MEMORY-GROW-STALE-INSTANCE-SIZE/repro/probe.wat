(module
  (import "env" "memory" (memory 1 65536 shared))
  (func (export "size") (result i32) (memory.size))
  (func (export "load") (param i32) (result i32) (i32.load8_u (local.get 0)))
  (func (export "store") (param i32 i32) (i32.store8 (local.get 0) (local.get 1)))
  (func (export "fill") (param $to i32) (param $len i32) (param $n i32)
    (loop $l
      (memory.fill (local.get $to) (i32.const 7) (local.get $len))
      (br_if $l (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
  (func (export "copy") (param $to i32) (param $from i32) (param $len i32) (param $n i32)
    (loop $l
      (memory.copy (local.get $to) (local.get $from) (local.get $len))
      (br_if $l (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))
