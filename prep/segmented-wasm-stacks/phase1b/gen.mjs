// Generates probes.wat (prep-only). WHY JS: it sits next to the JS harness that runs on the browser and Node hosts.
const K = [0, 8, 32, 128];
let w = `(module
  (memory (export "memory") 2 65536)
  (global $state (mut i32) (i32.const 0))
  (global $depth (mut i32) (i32.const 0))
  (global $budget (mut i32) (i32.const 0))
  (global $rem (mut i32) (i32.const 0))
  (global $sp (mut i32) (i32.const 65536))
  (global $pending (mut i32) (i32.const 0))
  (global $maxd (mut i32) (i32.const 0))
  (global $lim (mut i32) (i32.const -1))
  (func (export "set_lim") (param i32) (global.set $lim (local.get 0)))
`;
// ---- A. can Wasm catch an engine stack overflow?
w += `
  (func $inf (param $n i32) (result i32)
    (global.set $maxd (local.get $n))
    (i32.add (call $inf (i32.add (local.get $n) (i32.const 1))) (i32.const 1)))
  ;; 1 = caught by catch_all, 2 = caught by catch_all_ref (then returns), traps propagate to JS
  (func (export "catch_overflow") (result i32)
    (block $h
      (try_table (catch_all $h)
        (drop (call $inf (i32.const 0))))
      (return (i32.const 0)))
    (i32.const 1))
  (func (export "catch_overflow_ref") (result exnref)
    (block $h (result exnref)
      (try_table (catch_all_ref $h)
        (drop (call $inf (i32.const 0))))
      (return (ref.null exn))))
  (func (export "rethrow") (param $e exnref) (throw_ref (local.get $e)))
  (func (export "maxd") (result i32) (global.get $maxd))
  (func (export "reset") (global.set $maxd (i32.const 0)))
`;
// ---- B. frame size vs locals; dead = declared only, live = live across the call
for (const k of K) {
  let decl = "", set = "", sum = "";
  for (let j = 0; j < k; j++) {
    decl += ` (local $x${j} i32)`;
    set += `(local.set $x${j} (i32.add (local.get $n) (i32.const ${j + 1})))`;
    sum += `(local.set $r (i32.add (local.get $r) (local.get $x${j})))`;
  }
  w += `
  (func $dead${k} (param $n i32) (result i32)${decl}
    (global.set $maxd (local.get $n))
    (if (i32.eq (local.get $n) (global.get $lim)) (then (return (i32.const 0))))
    (i32.add (call $dead${k} (i32.add (local.get $n) (i32.const 1))) (local.get $n)))
  (func (export "dead${k}") (param $n i32) (result i32) (call $dead${k} (local.get $n)))
  (func $live${k} (param $n i32) (result i32) (local $r i32)${decl}
    (global.set $maxd (local.get $n))
    (if (i32.eq (local.get $n) (global.get $lim)) (then (return (i32.const 0))))
    ${set}
    (local.set $r (call $live${k} (i32.add (local.get $n) (i32.const 1))))
    ${sum}
    (local.get $r))
  (func (export "live${k}") (param $n i32) (result i32) (call $live${k} (local.get $n)))
`;
}
// ---- C. ablation of the segment check (budget never reached in the bench)
const body = (pre, post, entry) => `(param $n i32) (result i32) (local $r i32)
    (block $after
      ${entry}
      ${pre}
      (if (i32.eqz (local.get $n)) (then ${post.leaf} (return (i32.const 0))))
      (local.set $r (call SELF (i32.sub (local.get $n) (i32.const 1)))))
    ${post.after}
    ${post.exit}
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n))`;
const unwindAfter = `(if (i32.eq (global.get $state) (i32.const 1)) (then (i32.store (global.get $sp) (local.get $n)) (global.set $sp (i32.add (global.get $sp) (i32.const 4))) (return (i32.const 0))))`;
const rewindEntry = `(if (i32.eq (global.get $state) (i32.const 2)) (then (global.set $sp (i32.sub (global.get $sp) (i32.const 4))) (local.set $n (i32.load (global.get $sp))) (local.set $r (call SELF (i32.const 0))) (br $after)))`;
const V = {
  plain: body("", { leaf: "", after: "", exit: "" }, ""),
  cnt: body(`(global.set $depth (i32.add (global.get $depth) (i32.const 1)))`,
    { leaf: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))`, after: "", exit: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))` }, ""),
  cmp: body(`(if (i32.ge_u (global.get $depth) (global.get $budget)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0)))) (global.set $depth (i32.add (global.get $depth) (i32.const 1)))`,
    { leaf: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))`, after: "", exit: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))` }, ""),
  post: body(`(if (i32.ge_u (global.get $depth) (global.get $budget)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0)))) (global.set $depth (i32.add (global.get $depth) (i32.const 1)))`,
    { leaf: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))`, after: unwindAfter, exit: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))` }, ""),
  full: body(`(if (i32.ge_u (global.get $depth) (global.get $budget)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0)))) (global.set $depth (i32.add (global.get $depth) (i32.const 1)))`,
    { leaf: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))`, after: unwindAfter, exit: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))` }, rewindEntry),
  // one global: remaining budget, decremented on entry, restored on exit
  rem: body(`(if (i32.eqz (global.get $rem)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0)))) (global.set $rem (i32.sub (global.get $rem) (i32.const 1)))`,
    { leaf: `(global.set $rem (i32.add (global.get $rem) (i32.const 1)))`, after: unwindAfter, exit: `(global.set $rem (i32.add (global.get $rem) (i32.const 1)))` }, rewindEntry),
  // checks only, no counter writes on exit: remaining budget passed as a param
  param: null,
};
delete V.param;
// Single call site: the rewind path restores n and falls through to the
// original call instead of a duplicated call (as switch-dispatch does).
const full1 = `(param $n i32) (result i32) (local $r i32) (local $resume i32)
    (if (i32.eq (global.get $state) (i32.const 2))
      (then (global.set $sp (i32.sub (global.get $sp) (i32.const 4))) (local.set $n (i32.load (global.get $sp))) (local.set $resume (i32.const 1)))
      (else
        (if (i32.ge_u (global.get $depth) (global.get $budget)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0))))
        (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
        (if (i32.eqz (local.get $n)) (then (global.set $depth (i32.sub (global.get $depth) (i32.const 1))) (return (i32.const 0))))))
    (local.set $r (call SELF (select (i32.const 0) (i32.sub (local.get $n) (i32.const 1)) (local.get $resume))))
    ${unwindAfter}
    (global.set $depth (i32.sub (global.get $depth) (i32.const 1)))
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n))`;
// Plain plus a never-taken second call site.
const plain2 = `(param $n i32) (result i32) (local $r i32)
    (block $after
      (if (global.get $state) (then (local.set $r (call SELF (i32.const 0))) (br $after)))
      (if (i32.eqz (local.get $n)) (then (return (i32.const 0))))
      (local.set $r (call SELF (i32.sub (local.get $n) (i32.const 1)))))
    (i32.add (i32.mul (local.get $r) (i32.const 31)) (local.get $n))`;
V.full1 = full1; V.plain2 = plain2;
const postPre = `(if (i32.ge_u (global.get $depth) (global.get $budget)) (then (global.set $pending (local.get $n)) (global.set $state (i32.const 1)) (return (i32.const 0)))) (global.set $depth (i32.add (global.get $depth) (i32.const 1)))`;
const postPost = { leaf: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))`, after: unwindAfter, exit: `(global.set $depth (i32.sub (global.get $depth) (i32.const 1)))` };
V.e_br = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then unreachable))`);
V.e_phi = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $n (i32.const 0))))`);
V.e_load = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $n (i32.load (global.get $sp)))))`);

V.e_sl = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (global.set $sp (i32.sub (global.get $sp) (i32.const 4))) (local.set $n (i32.load (global.get $sp)))))`);
V.e_ld2 = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $n (i32.load (i32.sub (global.get $sp) (i32.const 4))))))`);
V.e_brout = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $r (i32.const 0)) (br $after)))`);
V.e_ldbr = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $n (i32.load (global.get $sp))) (br $after)))`);

const pad = (k) => `(if (i32.eq (global.get $state) (i32.const 3)) (then ${Array.from({length: k}, (_, i) => `(global.set $pending (i32.add (global.get $pending) (i32.const ${i + 1})))`).join(" ")}))`;
for (const k of [2, 4, 8, 16, 32]) { V[`pad${k}`] = body("", { leaf: "", after: "", exit: "" }, pad(k)); V[`postpad${k}`] = body(postPre, postPost, pad(k)); }

w += `\n  (func $cold_pad32 ${Array.from({length: 32}, (_, i) => `(global.set $pending (i32.add (global.get $pending) (i32.const ${i + 1})))`).join(" ")})
  (func $rw_pop (result i32) (global.set $sp (i32.sub (global.get $sp) (i32.const 4))) (i32.load (global.get $sp)))
  (func $uw_push (param $n i32) (i32.store (global.get $sp) (local.get $n)) (global.set $sp (i32.add (global.get $sp) (i32.const 4))))\n`;
V.pad32_out = body("", { leaf: "", after: "", exit: "" }, `(if (i32.eq (global.get $state) (i32.const 3)) (then (call $cold_pad32)))`);
V.full_out = body(postPre, { ...postPost, after: `(if (i32.eq (global.get $state) (i32.const 1)) (then (call $uw_push (local.get $n)) (return (i32.const 0))))` },
  `(if (i32.eq (global.get $state) (i32.const 2)) (then (local.set $n (call $rw_pop)) (local.set $r (call SELF (i32.const 0))) (br $after)))`);

V.e_sp = body(postPre, postPost, `(if (i32.eq (global.get $state) (i32.const 2)) (then (global.set $sp (i32.sub (global.get $sp) (i32.const 4)))))`);


for (const [name, b] of Object.entries(V)) {
  w += `\n  (func $v_${name} ${b.replaceAll("SELF", `$v_${name}`)})
  (func (export "bench_${name}") (param $depth i32) (param $iters i32) (result i32)
    (local $acc i32) (local $i i32)
    (global.set $budget (i32.const 1000000)) (global.set $rem (i32.const 1000000))
    (global.set $state (i32.const 0)) (global.set $depth (i32.const 0)) (global.set $sp (i32.const 65536))
    (loop $L
      (local.set $acc (i32.xor (i32.add (local.get $acc) (local.get $i)) (call $v_${name} (local.get $depth))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $L (i32.lt_u (local.get $i) (local.get $iters))))
    (if (global.get $state) (then unreachable))
    (local.get $acc))\n`;
}
w += ")\n";
process.stdout.write(w);
