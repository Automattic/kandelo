import { totalmem } from "node:os";
import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/shared/binary-resolver";
import type { ComputerUsage } from "../src/shared/types";
import { runCentralizedProgram } from "./centralized-test-helper";

const PROGRAMS = [
  ["wasm32", "programs/sysinfo.wasm"],
  ["wasm64", "programs/wasm64/sysinfo.wasm"],
] as const;
const PAGE = 65536;

async function run(path: string, computerUsage?: ComputerUsage, imageBuild = false) {
  const result = await runCentralizedProgram({
    programPath: resolveBinary(path),
    argv: ["sysinfo"],
    computerUsage,
    ...(imageBuild ? { imageBuildDeterminism: { seed: 1, epochSeconds: 1_700_000_000 } } : {}),
    timeout: 10_000,
    useDefaultRootfs: false,
  });
  expect(result.stderr).toBe("");
  expect(result.exitCode).toBe(0);
  const fields = Object.fromEntries(
    [...result.stdout.matchAll(/(\w+)=(\S+)/g)].map(([, key, value]) => [key, value]),
  );
  return { stdout: result.stdout, fields };
}

describe("sysinfo", () => {
  // A wasm32 caller's sizes are 32-bit: 32 GiB does not fit in bytes, so
  // the kernel counts in 64 KiB pages instead, as Linux does for 32-bit
  // callers. libc multiplies by mem_unit and reads the same total.
  it.each(PROGRAMS)(
    "reports the host's memory and load to %s programs",
    async (arch, path) => {
      const usage: ComputerUsage = {
        totalRam: 32 * 2 ** 30,
        freeRam: 3 * 2 ** 30 + 7 * PAGE,
        loads: [1.5, 0.25, 2],
      };
      const { stdout, fields } = await run(path, usage);
      expect(fields.total).toBe(String(usage.totalRam));
      expect(fields.free).toBe(String(usage.freeRam));
      expect(fields.unit).toBe(arch === "wasm32" ? String(PAGE) : "1");
      expect(fields.loads).toBe("98304,16384,131072");
      expect(Number(fields.procs)).toBeGreaterThanOrEqual(1);
      expect(Number(fields.uptime)).toBeGreaterThanOrEqual(0);
      expect(fields.phys).toBe(String(usage.totalRam));
      expect(fields.avphys).toBe(String(usage.freeRam));
      expect(stdout).toContain("getloadavg=3 1.50 0.25 2.00\n");
      expect(Math.abs(Number(fields.boottime) - Number(fields.uptime))).toBeLessThanOrEqual(1);
      expect(["9", "10"]).toContain(fields.timer);
      expect(stdout).toContain(`/proc/meminfo: MemTotal:       ${usage.totalRam / 1024} kB\n`);
      expect(stdout).toContain(`/proc/meminfo: MemFree:         ${usage.freeRam / 1024} kB\n`);
      expect(stdout).toMatch(/^\/proc\/loadavg: 1\.50 0\.25 2\.00 \d+\/\d+ \d+$/m);
      expect(stdout).toMatch(/^\/proc\/uptime: \d+\.\d\d \d+\.\d\d$/m);
      expect(stdout).toMatch(/^\/proc\/stat: cpu  \d+ 0 \d+ \d+ 0 0 0 0 0 0$/m);
    },
    30_000,
  );

  it("counts a wasm32 caller's memory in bytes when it fits", async () => {
    const { fields } = await run("programs/sysinfo.wasm", {
      totalRam: 2 * 2 ** 30,
      freeRam: 12345,
      loads: [0, 0, 0],
    });
    expect([fields.total, fields.free, fields.unit]).toEqual([String(2 * 2 ** 30), "12345", "1"]);
  }, 30_000);

  it.each(PROGRAMS)(
    "reports the Node host's own memory to %s programs by default",
    async (_arch, path) => {
      const { fields } = await run(path);
      const total = Number(fields.total);
      // A wasm32 caller sees whole pages when the bytes do not fit.
      const expected = totalmem() > 0xffff_ffff ? Math.floor(totalmem() / PAGE) * PAGE : totalmem();
      expect(total === totalmem() || total === expected).toBe(true);
      expect(Number(fields.free)).toBeGreaterThan(0);
      expect(Number(fields.free)).toBeLessThanOrEqual(total);
      expect(Number(fields.phys)).toBe(total);
    },
    30_000,
  );

  // The browser host does not know the computer under it, and an image builder
  // must not say. Both leave the figures to the kernel.
  it("reports the memory that programs may have when the host reports none", async () => {
    const { fields, stdout } = await run("programs/sysinfo.wasm", undefined, true);
    expect(Number(fields.total)).toBe(4 * 65_535 * PAGE);
    expect(Number(fields.free)).toBeLessThan(Number(fields.total));
    expect(Number(fields.free)).toBeGreaterThan(0);
    expect(stdout).toContain("getloadavg=3 0.00 0.00 0.00\n");
  }, 30_000);
});
