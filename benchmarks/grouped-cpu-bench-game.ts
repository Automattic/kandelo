// A windowless LÖVE game that times three CPU-bound workloads: a Lua
// table/math loop, a Box2D world, and a whole-file Ogg Vorbis decode (what
// `love.audio.newSource(path, "static")` does before it hands the samples
// to OpenAL). The same game runs as LÖVE's ordinary output and as its
// grouped (memory-group translated) output, so the time ratio is what
// grouped execution costs on that work. Used by benchmarks/grouped-love-cpu.ts
// (Node) and apps/browser-demos/test/grouped-cpu-bench.spec.ts (browser).
//
// Each round prints one line:
//   KBENCH <label> round <n>: lua <s> s, physics <s> s, decode <s> s, check <lua> <physics> <duration ms>
// The check values must agree between the two builds.

/** The Ogg file the decode reads: SNKRX's 260 s "04 Cascade" track, from
 * the love package's examples: its path in share/love-examples.zip, and
 * under /usr in the image. */
export const BENCH_OGG = 'share/love/examples/snkrx/assets/sounds/Kubbi - Ember - 04 Cascade.ogg';

export const BENCH_CONF = `function love.conf(t)
  t.window = nil
  t.modules.window = false
  t.modules.graphics = false
end
`;

export const BENCH_MAIN = `local clock = love.timer.getTime
local function lua_bench()
  local a = clock()
  local t, s = {}, 0
  for i = 1, 1000 do t[i] = 0 end
  for i = 1, 2000000 do t[i % 1000 + 1] = t[i % 1000 + 1] + math.sin(i) * 0.5; s = s + t[(i * 7) % 1000 + 1] end
  return clock() - a, s
end
local function physics_bench()
  local a = clock()
  local world = love.physics.newWorld(0, 0, true)
  local bodies = {}
  for i = 1, 200 do
    local b = love.physics.newBody(world, (i % 20) * 12, math.floor(i / 20) * 12, "dynamic")
    love.physics.newFixture(b, love.physics.newRectangleShape(10, 10))
    b:setLinearVelocity(math.sin(i) * 50, math.cos(i) * 50)
    bodies[i] = b
  end
  for step = 1, 600 do world:update(1 / 60) end
  local sum = 0
  for i = 1, 200 do local x, y = bodies[i]:getPosition(); sum = sum + x + y end
  return clock() - a, sum
end
local function decode_bench()
  local a = clock()
  local d = love.audio.newSource("snd.ogg", "static")
  return clock() - a, math.floor(d:getDuration() * 1000)
end
function love.load()
  local label = os.getenv("KBENCH_LABEL") or "?"
  local rounds = tonumber(os.getenv("KBENCH_ROUNDS") or "2")
  for round = 1, rounds do
    local l, ls = lua_bench()
    local p, ps = physics_bench()
    local dd, n = decode_bench()
    print(string.format("KBENCH %s round %d: lua %.3f s, physics %.3f s, decode %.3f s, check %.6g %.6g %d",
      label, round, l, p, dd, ls, ps, n))
    io.stdout:flush()
  end
  love.event.quit(0)
end
`;

export interface BenchRound { label: string; round: number; lua: number; physics: number; decode: number; check: string }

/** Parses the KBENCH lines of a run's output. */
export function parseBench(output: string): BenchRound[] {
  const rounds: BenchRound[] = [];
  for (const m of output.matchAll(/KBENCH (\S+) round (\d+): lua ([\d.]+) s, physics ([\d.]+) s, decode ([\d.]+) s, check (.+)/g)) {
    rounds.push({ label: m[1]!, round: Number(m[2]), lua: Number(m[3]), physics: Number(m[4]), decode: Number(m[5]), check: m[6]!.trim() });
  }
  return rounds;
}
