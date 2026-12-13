(module
  (memory 1)
  (export "caller" (func $caller))
  (func $caller (param $x i32) (result i32)
    ;;@ main.c:10:3:caller
    (i32.store (i32.const 0) (local.get $x))
    ;;@ main.c:11:10:caller
    (return
      ;;@ main.c:11:10:caller
      (call $callee
        ;;@ main.c:11:17:caller
        (i32.add (local.get $x) (i32.const 1))))
  )
  (func $callee (param $y i32) (result i32)
    ;;@ util.c:2:7:callee
    (i32.store (i32.const 4) (local.get $y))
    ;;@ util.c:3:10:callee
    (i32.mul
      ;;@ util.c:3:10:callee
      (local.get $y)
      ;;@ util.c:3:14:callee
      (i32.load (i32.const 0)))
  )
)
