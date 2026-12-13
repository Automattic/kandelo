(module
  (memory 1)
  (export "caller" (func $caller))
  (func $caller (param $x i32) (result i32)
    ;;@ main.c:10:3
    (i32.store (i32.const 0) (local.get $x))
    ;;@ main.c:11:10
    (return
      ;;@ main.c:11:10
      (call $callee
        ;;@ main.c:11:17
        (i32.add (local.get $x) (i32.const 1))))
  )
  (func $callee (param $y i32) (result i32)
    ;;@ util.c:2:7
    (i32.store (i32.const 4) (local.get $y))
    ;;@ util.c:3:10
    (i32.mul
      ;;@ util.c:3:10
      (local.get $y)
      ;;@ util.c:3:14
      (i32.load (i32.const 0)))
  )
)
