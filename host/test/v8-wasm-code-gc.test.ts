import { spawnSync } from "node:child_process";
import { beforeEach, describe, expect, it, vi } from "vitest";

describe("avoidWasmCodeCollectorCrash", () => {
  beforeEach(() => vi.resetModules());

  const flagsFor = async (versions: Record<string, string>) => {
    const { avoidWasmCodeCollectorCrash } = await import("../src/shared/v8-wasm-code-gc");
    const set = vi.fn();
    avoidWasmCodeCollectorCrash(versions, set);
    avoidWasmCodeCollectorCrash(versions, set);
    return set.mock.calls;
  };

  it("turns the collector off once on Node 24's V8", async () => {
    expect(await flagsFor({ v8: "13.6.233.17-node.41" })).toEqual([["--no-wasm-code-gc"]]);
  });

  it("leaves other engines alone", async () => {
    expect(await flagsFor({ v8: "12.4.254.21-node.33" })).toEqual([]);
    expect(await flagsFor({ v8: "14.6.202.9-node.12" })).toEqual([]);
    expect(await flagsFor({ v8: "13.6.0", bun: "1.3.0" })).toEqual([]);
  });

  // V8 ignores unknown flags set at run time; Node's command line refuses them.
  it("names a flag this Node knows", () => {
    const run = spawnSync(process.execPath, ["--no-wasm-code-gc", "--eval", ""], { encoding: "utf8" });
    expect(run).toMatchObject({ status: 0, stderr: "" });
  });
});
