;; Text form of the module that repro.html embeds as bytes.
;;
;;   f(d, a, b, c, e) = !( !(a | b | (c != 1) | (d != 0)) & (e == 0) )
;;
;; With a = 1 the OR is non-zero, so f(d, 1, 0, 1, 0) must be 1 for every d.
(module
  (func (export "f")
    (param $d i32) (param $a i32) (param $b i32) (param $c i32) (param $e i32)
    (result i32)
    (local $r i32)
    (if
      (i32.eqz
        (i32.and
          (i32.eqz
            (i32.or
              (i32.or (local.get $a) (local.get $b))
              (i32.or
                (i32.ne (local.get $c) (i32.const 1))
                (i32.ne (local.get $d) (i32.const 0)))))
          (i32.eqz (local.get $e))))
      (then (local.set $r (i32.const 1))))
    (local.get $r)))
