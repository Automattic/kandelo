;; The SDK continuation provider's link protocol (sdk/kandelo/continuation),
;; written in WAT so a test can hold every reference class across a suspend.
;; There are two continuations, and `select` picks the one that `enter`
;; drives. Continuation n has its capture record at 0x40000 + 32n and its
;; stack in [0x48000 + 0x8000n, 0x50000 + 0x8000n). The caller's stack window
;; is [0x58000, 0x60000). The test hosts use memory below 0x40000.
;;
;; A test prepends a `kernel.kernel_fork` import to make the program able to
;; fork; without it the module cannot.
(module
  (type $entry (func (param i32)))
  (type $seven_type (func (param i32) (result i32)))
  (type $pair (struct (field i32) (field i32)))
  (import "h" "object" (func $object (result externref)))
  (import "h" "same" (func $same (param externref)))
  (import "env" "memory" (memory 8))
  (tag $thrown (export "thrown") (param i32))
  (global $__stack_pointer (export "sp") (mut i32) (i32.const 0x60000))
  (global (export "__stack_limit") (mut i32) (i32.const 0x58000))
  (global (export "__stack_base") (mut i32) (i32.const 0x60000))
  (table $functions (export "__indirect_function_table") 4 funcref)
  (elem (table $functions) (i32.const 1) func $body)
  (elem (table $functions) (i32.const 2) func $interleaved)
  (elem (table $functions) (i32.const 3) func $tail)
  (elem declare func $seven)

  ;; FRESH 0, RUNNING 1, CAPTURING 2, SUSPENDED 3, REPLAYING 4, FINISHED 5
  (global $phase (export "phase") (mut i32) (i32.const 0))
  (global $cursor (mut i32) (i32.const 0))
  (global $pending (mut i32) (i32.const 0))
  ;; Frames and reference vectors come from a bump heap at [0x41000,
  ;; 0x44800) or, for continuation 1, [0x44800, 0x48000), reset when a
  ;; replay finishes. Vector addresses are listed from 0x40400; only
  ;; continuation 0 holds references.
  (global $selected (mut i32) (i32.const 0))
  (global $heap (mut i32) (i32.const 0x41000))
  (global $vectors (mut i32) (i32.const 0))
  (global $tracked (export "tracked") (mut i32) (i32.const 0))
  (global $cleared (export "cleared") (mut i32) (i32.const 0))

  (func $require (param i32) local.get 0 i32.eqz if unreachable end)
  (func $allocate (param $bytes i32) (result i32)
    global.get $heap
    global.get $heap local.get $bytes i32.add i32.const 15 i32.add i32.const -16 i32.and
    global.set $heap)

  (func $heap_base (result i32)
    i32.const 0x41000 global.get $selected i32.const 0x3800 i32.mul i32.add)
  (func $record (result i32)
    i32.const 0x40000 global.get $selected i32.const 5 i32.shl i32.add)

  ;; Keep the current continuation's provider state at record + 16 and load
  ;; the other's. A state that was never entered is all zero.
  (func (export "select") (param $continuation i32)
    call $record global.get $phase i32.store offset=16
    call $record global.get $cursor i32.store offset=20
    call $record global.get $heap i32.store offset=24
    local.get $continuation global.set $selected
    call $record i32.load offset=16 global.set $phase
    call $record i32.load offset=20 global.set $cursor
    call $record i32.load offset=24 global.set $heap
    global.get $heap i32.eqz if call $heap_base global.set $heap end)

  ;; Placeholders that the instrumenter replaces.
  (func $unwind_begin (export "__kandelo_local_continuation_unwind_begin") (param i32) unreachable)
  (func (export "__kandelo_local_continuation_unwind_end") unreachable)
  (func (export "__kandelo_local_continuation_rewind_begin") (param i32) unreachable)
  (func $rewind_end (export "__kandelo_local_continuation_rewind_end") unreachable)
  (func $dispatch (export "__kandelo_local_continuation_dispatch_v2")
    (param i32 i32 i32 i32 i32 i32) (result i32) unreachable)
  (func $clear (export "__kandelo_local_continuation_clear_reference") (param i32 i32) unreachable)
  (func $resolve_sites (export "__kandelo_local_continuation_resolve_sites")
    (param i32 i32 i32) (result i32) unreachable)
  (func $sites_map (export "__kandelo_local_continuation_sites_map") (result i32) unreachable)
  (func $set_sites_map (export "__kandelo_local_continuation_set_sites_map") (param i32) unreachable)

  (func (export "__kandelo_local_continuation_dispatch_finish") (param $suspended i32)
    local.get $suspended
    if
      global.get $phase i32.const 2 i32.eq call $require
      i32.const 3 global.set $phase
    else
      global.get $phase i32.const 1 i32.eq call $require
      i32.const 5 global.set $phase
    end)

  (func $suspend (export "__kandelo_local_continuation_suspend")
    (local $vector i32) (local $i i32) (local $slot i32)
    global.get $phase i32.const 4 i32.eq
    if
      global.get $cursor i32.eqz call $require
      call $rewind_end
      i32.const 1 global.set $phase
      ;; Release the replayed capture's references, as discard_capture does.
      block $done
        loop $each_vector
          global.get $vectors i32.eqz br_if $done
          global.get $vectors i32.const 1 i32.sub global.set $vectors
          global.get $vectors i32.const 2 i32.shl i32.load offset=0x40400 local.set $vector
          i32.const 0 local.set $i
          block $slots_done
            loop $each_slot
              local.get $i local.get $vector i32.load offset=4 i32.ge_u br_if $slots_done
              local.get $vector local.get $i i32.const 3 i32.shl i32.add local.tee $slot
              i32.load offset=12
              if
                local.get $slot i32.load offset=8
                local.get $slot i32.load offset=12
                call $clear
                global.get $cleared i32.const 1 i32.add global.set $cleared
              end
              local.get $i i32.const 1 i32.add local.set $i
              br $each_slot
            end
          end
          br $each_vector
        end
      end
      call $heap_base global.set $heap
      return
    end
    global.get $phase i32.const 1 i32.eq call $require
    i32.const 2 global.set $phase
    call $record call $unwind_begin)

  ;; Frame node: site slot +0, size +4, previous +8, payload +24.
  (func (export "__kandelo_local_continuation_reserve") (param $size i32) (result i32)
    (local $node i32)
    global.get $phase i32.const 2 i32.eq call $require
    global.get $pending i32.eqz call $require
    local.get $size i32.const 24 i32.add call $allocate local.tee $node
    local.get $size i32.store offset=4
    local.get $node global.set $pending
    local.get $node i32.const 24 i32.add)

  ;; This program loads no side module.
  (func (export "__kandelo_local_continuation_reserve_library") (param i32 i32) (result i32)
    unreachable)

  (func (export "__kandelo_local_continuation_commit") (param $payload i32)
    (local $node i32)
    local.get $payload i32.const 24 i32.sub local.tee $node
    global.get $pending i32.eq call $require
    local.get $node global.get $cursor i32.store offset=8
    local.get $node global.set $cursor
    i32.const 0 global.set $pending)

  (func $peek (export "__kandelo_local_continuation_peek") (param $size i32) (result i32)
    global.get $cursor call $require
    global.get $cursor i32.load offset=4 local.get $size i32.eq call $require
    global.get $cursor i32.const 24 i32.add)

  (func (export "__kandelo_local_continuation_next") (param $size i32) (result i32)
    (local $payload i32)
    local.get $size call $peek local.set $payload
    global.get $cursor i32.load offset=8 global.set $cursor
    local.get $payload)

  ;; The first payload word is the zero-based activation ordinal.
  (func (export "__kandelo_local_continuation_resume_peek") (param i32) (result i32)
    global.get $cursor i32.eqz
    if (result i32) i32.const 0
    else global.get $cursor i32.load offset=24 i32.const 1 i32.add end)

  ;; Resolves every frame's site afresh; the SDK provider keeps the slots of
  ;; the sites this instance has seen. A site is the payload's first two words.
  (func (export "__kandelo_local_continuation_resume_sites") (result i32)
    (local $outermost i32) (local $frame i32) (local $count i32) (local $slot i32)
    global.get $phase i32.const 4 i32.eq call $require
    call $sites_map call $set_sites_map
    global.get $cursor local.tee $outermost local.set $frame
    loop $collect
      local.get $count i32.const 3 i32.shl local.get $frame i64.load offset=24 i64.store offset=0x40800
      local.get $count i32.const 1 i32.add local.set $count
      local.get $frame i32.load offset=8 local.tee $frame br_if $collect
    end
    i32.const 0 i32.const 0x40800 local.get $count call $resolve_sites local.set $slot
    local.get $outermost local.set $frame
    loop $assign
      local.get $frame local.get $slot i32.store
      local.get $slot i32.const 1 i32.add local.set $slot
      local.get $frame i32.load offset=8 local.tee $frame br_if $assign
    end
    i32.const 0 global.set $cursor
    local.get $outermost)

  ;; Only on-demand output calls these.
  (func (export "__kandelo_local_continuation_restored") unreachable)
  (func (export "__kandelo_local_continuation_leave") (result i32) unreachable)

  ;; Reference vector: size +0, used +4, then (kind +8, index +12) slots.
  (func (export "__kandelo_local_continuation_vector_begin") (param $size i32) (result i32)
    (local $vector i32)
    global.get $pending call $require
    local.get $size i32.const 3 i32.shl i32.const 8 i32.add call $allocate local.tee $vector
    local.get $size i32.store
    local.get $vector i32.const 0 i32.store offset=4
    ;; Null references are appended as index 0 without being tracked.
    local.get $vector i32.const 8 i32.add i32.const 0 local.get $size i32.const 3 i32.shl memory.fill
    global.get $vectors i32.const 2 i32.shl local.get $vector i32.store offset=0x40400
    global.get $vectors i32.const 1 i32.add global.set $vectors
    local.get $vector)

  (func $slot (param $vector i32) (param $position i32) (result i32)
    local.get $vector local.get $position i32.const 3 i32.shl i32.add)

  (func (export "__kandelo_local_continuation_track_reference") (param $kind i32) (param $index i32)
    (local $vector i32) (local $slot i32)
    global.get $vectors call $require
    global.get $vectors i32.const 1 i32.sub i32.const 2 i32.shl i32.load offset=0x40400
    local.tee $vector local.get $vector i32.load offset=4 call $slot local.set $slot
    local.get $index call $require
    local.get $slot local.get $kind i32.store offset=8
    local.get $slot local.get $index i32.store offset=12
    global.get $tracked i32.const 1 i32.add global.set $tracked)

  (func (export "__kandelo_local_continuation_vector_append") (param $vector i32) (param $index i32)
    local.get $vector local.get $vector i32.load offset=4 call $slot
    i32.load offset=12 local.get $index i32.eq call $require
    local.get $vector local.get $vector i32.load offset=4 i32.const 1 i32.add i32.store offset=4)

  (func (export "__kandelo_local_continuation_vector_finish") (param $vector i32) (result i32)
    local.get $vector i32.load offset=4 local.get $vector i32.load i32.eq call $require
    local.get $vector)

  (func (export "__kandelo_local_continuation_vector_get") (param $vector i32) (param $position i32) (result i32)
    local.get $vector local.get $position call $slot i32.load offset=12)

  (func $seven (type $seven_type) local.get 0 i32.const 7 i32.add)

  ;; Holds one reference of each class across two suspends, then rethrows
  ;; the exception it caught before the first suspend.
  (func $body (type $entry)
    (local $object externref) (local $exception exnref) (local $function funcref)
    (local $small anyref) (local $pair (ref null $pair))
    call $object local.set $object
    ref.func $seven local.set $function
    i32.const 42 ref.i31 local.set $small
    i32.const 5 i32.const 6 struct.new $pair local.set $pair
    block $caught (result exnref)
      try_table (catch_all_ref $caught)
        i32.const 7 throw $thrown
      end
      unreachable
    end
    local.set $exception
    call $suspend
    local.get $object call $same
    call $suspend
    local.get $object call $same
    i32.const 1 local.get $function ref.cast (ref $seven_type) call_ref $seven_type
    i32.const 8 i32.eq call $require
    local.get $small ref.cast (ref i31) i31.get_s i32.const 42 i32.eq call $require
    local.get $pair struct.get $pair 0 local.get $pair struct.get $pair 1 i32.add
    i32.const 11 i32.eq call $require
    local.get $exception throw_ref)

  ;; Suspends twice, the first time inside a call, on a stack slot of its
  ;; own. Its result is the argument plus 25, or 26 when that is zero.
  (global $counter (export "counter") (mut i32) (i32.const 0))
  (global $result (export "result") (mut i32) (i32.const 0))
  (func $suspend_and_add (param i32) (result i32)
    call $suspend
    local.get 0 i32.const 10 i32.add)
  (func $child (param i32) (result i32)
    local.get 0
    if (result i32) i32.const 3 call $suspend_and_add
    else i32.const 4 call $suspend_and_add end
    local.get 0 i32.add)
  (func $interleaved (type $entry)
    (local $prior i32) (local $value i32)
    global.get $__stack_pointer local.tee $prior i32.const 16 i32.sub
    global.set $__stack_pointer
    local.get $prior i32.const 4 i32.sub local.get 0 i32.store
    global.get $counter i32.const 1 i32.add global.set $counter
    local.get 0 call $child local.set $value
    global.get $counter i32.const 1 i32.add global.set $counter
    i32.const 2 call $suspend_and_add local.get $value i32.add global.set $result
    local.get $prior i32.const 4 i32.sub i32.load local.get 0 i32.eq call $require
    global.get $__stack_pointer local.get $prior i32.const 16 i32.sub i32.eq call $require
    local.get $prior global.set $__stack_pointer)

  ;; Its last suspend is a tail call, so nothing of it is left to save. With
  ;; a nonzero argument it suspends once before that, in a frame of its own.
  (func $tail (type $entry)
    local.get 0
    if
      call $suspend
      global.get $counter i32.const 1 i32.add global.set $counter
      i32.const 0 return_call $tail
    end
    return_call $suspend)

  ;; Enter the selected continuation, whose function is at table index
  ;; `entry`; `resume` is nonzero after a suspension.
  (func (export "enter") (param $entry i32) (param $argument i32) (param $resume i32) (result i32)
    (local $bottom i32)
    i32.const 0x48000 global.get $selected i32.const 15 i32.shl i32.add local.set $bottom
    local.get $resume
    if
      global.get $phase i32.const 3 i32.eq call $require
      i32.const 4 global.set $phase
    else
      global.get $phase i32.eqz call $require
      i32.const 1 global.set $phase
    end
    call $record local.get $bottom local.get $bottom i32.const 0x8000 i32.add
    local.get $entry local.get $argument local.get $resume
    call $dispatch)
)
