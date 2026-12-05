// Grouped vs ordinary execution of the same LÖVE in a browser: the
// windowless CPU game in benchmarks/grouped-cpu-bench-game.ts (a Lua loop,
// a Box2D world, a whole-file Ogg Vorbis decode) runs as LÖVE's ordinary
// output from the shell, then grouped (a kgpu display launch, which runs
// the memory-group translated output), then ordinary again, all in one
// page. The spec checks that both builds did the same work and reports the
// per-workload times and grouped / ordinary ratios in its annotations and
// in grouped-cpu-bench.json. The Node counterpart is
// benchmarks/grouped-love-cpu.ts; the measurements it supports are in
// docs/measurements/2026-12-05-grouped-translator-fast-path.md.
//
// Run: npx playwright test test/grouped-cpu-bench.spec.ts --project=chromium
import { writeFileSync } from "node:fs";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoMachine } from "./support/kandelo-machine";
import { encodeBootDescriptor } from "../../../web-libs/kandelo-session/src/boot-descriptor";
import { createInlineBootInput } from "../../../web-libs/kandelo-session/src/boot-inputs";
import type { BootDescriptor } from "../../../web-libs/kandelo-session/src/kernel-host";
import { BENCH_CONF, BENCH_MAIN, BENCH_OGG, parseBench } from "../../../benchmarks/grouped-cpu-bench-game";

async function scriptFragment(script: string) {
  const descriptor: BootDescriptor = {
    version: 1, id: "grouped-cpu-bench", title: "Grouped CPU benchmark",
    base: "kandelo:shell@abi50",
    runtime: { arch: "wasm32", kernel: "kernel@local", memoryPages: 2048, features: [], time: "real" },
    packages: [], mounts: [{ path: "/", source: "image", ref: "shell.vfs@local" }],
    boot: { argv: ["/bin/login"], cwd: "/root", env: {},
      inputs: [await createInlineBootInput({ id: "script", filename: "bench.sh",
        bytes: new TextEncoder().encode(script), compression: "gzip" })],
      parameters: { runScript: "script" } },
  };
  return (await encodeBootDescriptor(descriptor)).fragment;
}

test("grouped and ordinary LÖVE do the same CPU work; report the cost", async ({ page }) => {
  test.setTimeout(600_000);
  const script = `mkdir -p /tmp/kbench && cd /tmp/kbench
cat > conf.lua <<'LUA'
${BENCH_CONF}
LUA
cat > main.lua <<'LUA'
${BENCH_MAIN}
LUA
cp "/usr/${BENCH_OGG}" /tmp/kbench/snd.ogg
KBENCH_LABEL=ordinary /usr/bin/love /tmp/kbench > /tmp/kbench-ordinary.log 2>&1
kandelo-page-terminal --display=kms "KBENCH_LABEL=grouped /usr/bin/love /tmp/kbench > /tmp/kbench-grouped.log 2>&1" &
for i in $(seq 1 400); do grep -q 'round 2\\|rror' /tmp/kbench-grouped.log 2>/dev/null && break; sleep 1; done
KBENCH_LABEL=ordinary /usr/bin/love /tmp/kbench >> /tmp/kbench-ordinary.log 2>&1
cat /tmp/kbench-ordinary.log /tmp/kbench-grouped.log
echo KBENCH-$((40+2))-DONE
`;
  await gotoMachine(page, "love", { hash: await scriptFragment(script) });
  await page.bringToFront();
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  const output = () => page.locator(".xterm-rows > div").allTextContents().then(rows => rows.join("\n"));
  await expect.poll(output, { timeout: 540_000, intervals: [2_000] }).toContain("KBENCH-42-DONE");
  const rounds = parseBench(await output());
  const ordinary = rounds.filter(r => r.label === "ordinary"), grouped = rounds.filter(r => r.label === "grouped");
  expect(ordinary, await output()).toHaveLength(4);
  expect(grouped, await output()).toHaveLength(2);
  // Both builds did the same work.
  expect(new Set(rounds.map(r => r.check)).size, await output()).toBe(1);
  const median = (values: number[]) => { const s = [...values].sort((a, b) => a - b); return s[s.length >> 1]!; };
  const summary = Object.fromEntries((["lua", "physics", "decode"] as const).map(work => {
    const o = median(ordinary.map(r => r[work])), g = median(grouped.map(r => r[work]));
    return [work, { ordinary: o, grouped: g, ratio: +(g / o).toFixed(2) }];
  }));
  for (const [work, s] of Object.entries(summary)) {
    test.info().annotations.push({ type: "grouped-cpu", description: `${work}: ordinary ${s.ordinary} s, grouped ${s.grouped} s, x${s.ratio}` });
  }
  writeFileSync(test.info().outputPath("grouped-cpu-bench.json"), JSON.stringify({ rounds, summary }, null, 2));
  console.log(JSON.stringify(summary));
});
