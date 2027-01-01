// SNKRX under LÖVE on a kgpu display: time to its first frame, and the draw
// and simulation rates of its first 20 s in the arena. LÖVE runs grouped
// there (memory-group translated code), and SNKRX is the heaviest LÖVE
// example. Two upstream-style patches shape what is measured
// (packages/registry/love/patches/snkrx/0003, 0004): its music streams
// instead of decoding six tracks whole at start, and its fixed 60 Hz update
// runs at most four steps per drawn frame, so on a slow host system it plays in slow
// motion instead of drawing almost nothing. The draw floor alone would let
// that slow motion pass, so the arena's fixed updates per second have their
// own floor.
//
// A harness appended to the game's main.lua drives it as a player would:
// arena run button, buy one unit, go to the arena (pointer capture makes
// Playwright clicks unreliable there), then counts frames drawn and fixed
// updates run while the arena is the current state, for 20 s, and quits.
// Times are the guest's.
// A fixed guest seed and simulation-time input timing keep the shop offer
// and the opening arena workload comparable across browser runs.
//
// Floors. Before the patches (round 13c, Apple M-series, one-minute load
// 2-7 from other worktrees' jobs): first frame 21 s on Chromium and WebKit,
// 26 s on Firefox; arena 37.1 / 44.4 / 17.1 frames/s and 60.0 / 60.0 / 57.5
// updates/s on Chromium / WebKit / Firefox. The fixed rate is 60/s, which
// every engine held before the bound existed. The floors are a first frame
// within 30 s, at least 18 arena frames/s, and at least 48 arena updates/s
// (80% of the fixed rate). KANDELO_SNKRX_PERTURB=<factor> stretches every
// fixed update and every draw to that multiple of its own cost, emulating
// slower translated code (1.8 is the Box2D and Vorbis cost before the
// translator fast path); a perturbed run must fail a floor.
//
// Firefox clears the simulation floor with a thin margin (48.5-53.3
// updates/s after the LÖVE audio fix); see docs/browser-support.md.
//
// What one run shows: a collapse, not a loss. The same code drew 30 to 53
// frames/s in Chromium on one day (nine runs), so compare two states by
// several runs of each in turns.
//
// Run: npx playwright test test/kandelo-love-snkrx.spec.ts --project=chromium
import { setInternalsOpen } from "./support/dock";
import { kmsSurface } from "./support/kms-geometry";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputer } from "./support/kandelo-computer";
import { encodeBootDescriptor } from "../../../web-libs/kandelo-session/src/boot-descriptor";
import { createInlineBootInput } from "../../../web-libs/kandelo-session/src/boot-inputs";
import type { BootDescriptor } from "../../../web-libs/kandelo-session/src/kernel-host";

const FIRST_FRAME_CEILING_S = 30;
const ARENA_FLOOR_FPS = 18;
const ARENA_WINDOW_S = 20;
const ARENA_FLOOR_UPS = 48;

async function scriptFragment(script: string) {
  const descriptor: BootDescriptor = {
    version: 1, id: "snkrx-frame-rate", title: "SNKRX frame rate",
    base: "kandelo:shell@abi50",
    runtime: { arch: "wasm32", kernel: "kernel@local", features: [], time: "real" },
    packages: [], mounts: [{ path: "/", source: "image", ref: "shell.vfs@local" }],
    boot: { argv: ["/bin/login"], cwd: "/root", env: {},
      inputs: [await createInlineBootInput({ id: "script", filename: "snkrx.sh",
        bytes: new TextEncoder().encode(script), compression: "gzip" })],
      parameters: { runScript: "script" } },
  };
  return (await encodeBootDescriptor(descriptor)).fragment;
}

// Wraps the game's love.run step after main.lua has defined it.
const HARNESS = String.raw`
local __clock, __run = love.timer.getTime, love.run
local __stretch = tonumber(os.getenv("KSNKRX_STRETCH") or "1")
function love.run()
  local random_init = Random.init
  function Random:init(seed) return random_init(self, seed or 0x534e4b52) end
  local step = __run()
  Random.init = random_init
  local function stretched(f)
    return function(...)
      local a = __clock()
      f(...)
      if __stretch > 1 then local until_t = a + (__clock() - a) * __stretch; while __clock() < until_t do end end
    end
  end
  local first, s1, s2, s3, arena_t, arena_frames, arena_updates
  local timed_update = stretched(update)
  update = function(...)
    if arena_t and main and main.current and main.current.is and main.current:is(Arena) then arena_updates = arena_updates + 1 end
    timed_update(...)
    local cur = main and main.current
    if first and not s1 and time >= 6 and cur and cur.arena_run_button then
      s1 = time
      cur.arena_run_button.action(cur.arena_run_button)
    elseif s1 and not s2 and cur and cur.cards and cur.units and time - s1 >= 4 then
      s2 = time
      local unit = cur.cards[1].unit
      print("KSNKRX scene 0x534e4b52 " .. unit); io.stdout:flush()
      cur:buy(unit, 1)
    elseif s2 and not s3 and cur and cur.units and time - s2 >= 2 then
      s3 = true
      locked_state = {locked = cur.locked, cards = {}}
      main:add(Arena'arena')
      main:go_to('arena', cur.level, cur.loop, cur.units, cur.passives, cur.shop_level, cur.shop_xp, cur.locked)
    end
  end
  draw = stretched(draw)
  return function()
    local r = step()
    local now, cur = __clock(), main and main.current
    if not first then first = now; print("KSNKRX first-frame " .. os.time()); io.stdout:flush() end
    local in_arena = cur and Arena and cur.is and cur:is(Arena)
    if s3 and in_arena and not arena_t then arena_t, arena_frames, arena_updates = now, 0, 0 end
    if arena_t then
      if in_arena then arena_frames = arena_frames + 1 end
      if not in_arena or now - arena_t >= ${ARENA_WINDOW_S} then
        print(string.format("KSNKRX arena %d frames %d updates in %.2f s", arena_frames, arena_updates, now - arena_t)); io.stdout:flush()
        love.event.quit(0)
      end
    end
    return r
  end
end
`;

async function terminalRows(page: Page) {
  return (await page.locator(".xterm-rows > div").allTextContents()).join("\n");
}

test("SNKRX starts within its ceiling and keeps both arena rates above their floors", async ({ page }) => {
  test.setTimeout(420_000);
  const stretch = Number(process.env.KANDELO_SNKRX_PERTURB ?? 1);
  const script = `rm -rf /tmp/snkrx && cp -R /usr/share/love/examples/snkrx /tmp/snkrx
cat >> /tmp/snkrx/main.lua <<'LUA'
${HARNESS}
LUA
echo "KSNKRX start $(date +%s)" > /tmp/snkrx.log
kandelo-page-terminal --display=kms "KSNKRX_STRETCH=${stretch} /usr/bin/love /tmp/snkrx >> /tmp/snkrx.log 2>&1" &
for i in $(seq 1 300); do grep -q 'KSNKRX arena\\|rror' /tmp/snkrx.log && break; sleep 1; done
grep KSNKRX /tmp/snkrx.log; grep -i error /tmp/snkrx.log | head -5
echo KSNKRX-$((40+2))-DONE
`;
  await gotoComputer(page, "love", { hash: await scriptFragment(script) });
  await page.bringToFront();
  await setInternalsOpen(page, false);
  await page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true }).click();
  const surface = kmsSurface(page);
  await expect.poll(async () => Number(await surface.getAttribute("data-kms-present-count") ?? 0),
    { timeout: 180_000, intervals: [500] }).toBeGreaterThan(0);
  // The harness quits after ~12 s of menus and 20 s of arena.
  await page.waitForTimeout(40_000);
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect.poll(() => terminalRows(page), { timeout: 240_000, intervals: [2_000] }).toContain("KSNKRX-42-DONE");
  const text = await terminalRows(page);
  console.log(text.match(/KSNKRX scene 0x534e4b52 \S+/)?.[0]);
  const start = Number(text.match(/KSNKRX start (\d+)/)?.[1]);
  const first = Number(text.match(/KSNKRX first-frame (\d+)/)?.[1]);
  const arena = text.match(/KSNKRX arena (\d+) frames (\d+) updates in ([\d.]+) s/);
  expect(arena, text).not.toBeNull();
  const firstFrameS = first - start, frames = Number(arena![1]), updates = Number(arena![2]);
  const seconds = Number(arena![3]);
  const fps = frames / seconds, ups = updates / seconds;
  test.info().annotations.push({ type: "snkrx", description:
    `first frame ${firstFrameS} s after launch; arena ${frames} frames and ${updates} updates in ${seconds} s `
      + `(${fps.toFixed(1)} frames/s, ${ups.toFixed(1)} updates/s); stretch ${stretch}` });
  console.log(`SNKRX first frame ${firstFrameS} s; arena ${fps.toFixed(1)} frames/s, ${ups.toFixed(1)} updates/s `
    + `over ${seconds} s; stretch ${stretch}`);
  // The arena must last long enough to measure: a game over in the first
  // seconds would make the rate meaningless.
  expect(seconds, text).toBeGreaterThanOrEqual(10);
  expect.soft(firstFrameS, `SNKRX time to first frame\n${text}`).toBeLessThanOrEqual(FIRST_FRAME_CEILING_S);
  expect.soft(fps, `SNKRX arena frames per second\n${text}`).toBeGreaterThanOrEqual(ARENA_FLOOR_FPS);
  expect.soft(ups, `SNKRX arena updates per second\n${text}`).toBeGreaterThanOrEqual(ARENA_FLOOR_UPS);
});
