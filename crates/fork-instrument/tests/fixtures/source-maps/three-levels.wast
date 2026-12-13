(module
  (memory 1)
  (export "a" (func $a))
  (func $a
    ;;@ a.c:5:3:a
    (call $b)
    ;;@ a.c:6:3:a
    (i32.store (i32.const 0) (i32.const 1)))
  (func $b
    ;;@ b.c:2:3:b
    (i32.store (i32.const 4) (i32.const 2))
    ;;@ b.c:3:3:b
    (call $c))
  (func $c
    ;;@ c.c:7:5:c
    (i32.store (i32.const 8) (i32.const 3)))
)
