/**
 * C recursion that fits on Ruby's main stack but overflows a small fiber
 * stack, for the Node and browser tests. It overflows several times because
 * the number of bytes left when a frame no longer fits varies. The parked
 * fibers' stacks come from the same pool, so an overflow that is not stopped
 * can damage one of them.
 *
 * WHY these methods: their frames are small, so an overflow often leaves too
 * few bytes for any frame, which the guard's handler has to survive. The depth
 * fits Chromium's own call stack, which ends below 300 levels. The Ruby VM
 * stack is made large so that it is not what runs out.
 */
export const FIBER_STACK_OVERFLOW_ENV = [
  "RUBY_FIBER_MACHINE_STACK_SIZE=65536",
  "RUBY_FIBER_VM_STACK_SIZE=1048576",
];

export const FIBER_STACK_OVERFLOW_PROGRAM = `
$stdout.sync = true
nested = []
170.times { nested = [nested] }
puts "main #{nested.inspect.size}"

parked = Array.new(8) do |i|
  Fiber.new { text = "fiber #{i}"; Fiber.yield; text }
end
parked.each(&:resume)
overflows = [-> { nested.inspect }, -> { nested.hash }, -> { nested == [nested] }]
(overflows * 2).each do |recurse|
  Fiber.new(&recurse).resume
  puts "not stopped"
rescue SystemStackError => e
  puts e.message
end
puts parked.map(&:resume).join(",")
`;

export const FIBER_STACK_OVERFLOW_OUTPUT = [
  "main 342",
  ...Array.from({ length: 6 }, () => "stack level too deep"),
  Array.from({ length: 8 }, (_, i) => `fiber ${i}`).join(","),
  "",
].join("\n");
