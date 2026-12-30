import { execFileSync } from "node:child_process";

import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { runCentralizedProgram } from "./centralized-test-helper";
import {
  buildRustStackerDemo,
  RUST_STACKER_DEMO_GUEST_PATH,
  type RustStackerDemo,
} from "./fixtures/rust-stacker-demo";

// WHY: registry libc has no Kandelo module and registry psm does not move
// Kandelo's stack window, so wasm32-kandelo-cargo builds both as the SDK's
// ports from a private lockfile (sdk/rust/README.md, "SDK-owned crate
// ports"). The browser twin is apps/browser-demos/test/rust-sdk-crates.spec.ts.
function hasToolchain(): boolean {
  for (const tool of ["cargo", "wasm32-kandelo-cc"]) {
    try {
      execFileSync(tool, ["--version"], { stdio: "ignore" });
    } catch {
      return false;
    }
  }
  return true;
}

describe.skipIf(!hasToolchain())("Rust registry crates through the SDK's ports", () => {
  let demo: RustStackerDemo;
  beforeAll(() => {
    demo = buildRustStackerDemo();
  }, 1_800_000);
  afterAll(() => demo?.cleanup());

  it("leaves the project's Cargo.lock unchanged", () => {
    expect(demo.lockAfter).toBe(demo.lockBefore);
    expect(demo.lockBefore).toContain('name = "libc"\nversion = "0.2.192"');
  });

  it("names the ports on stderr, in ports.txt and in cargo tree", () => {
    expect(demo.buildLog).toMatch(
      /^Kandelo: using the SDK's port of libc 0\.2\.191 for Cargo\.lock's 0\.2\.192 \(\S+\/libc-kandelo\)$/m);
    expect(demo.buildLog).toMatch(
      /^Kandelo: using the SDK's port of psm 0\.1\.32 \(crates\.io source patched by \S+\/sdk\/rust\/crate-patches\/psm-0\.1\.32\.patch\)$/m);
    expect(demo.buildLog).toMatch(/^Kandelo: ports listed in \S+\/kandelo-sdk-crates\/ports\.txt$/m);
    expect(demo.record).toMatch(/^libc\t0\.2\.192\t0\.2\.191\t\S+\/libc-kandelo\t-$/m);
    expect(demo.record).toMatch(/^psm\t0\.1\.32\t0\.1\.32\t\S+\/psm-0\.1\.32\.patch\t[0-9a-f]{64}$/m);
    const tree = demo.cargo(["tree", "--locked"]);
    expect(tree.stdout).toMatch(/libc v0\.2\.191 \(\S+\/libc-kandelo\)/);
    expect(tree.stdout).toMatch(/psm v0\.1\.32 \(\S+\/kandelo-sdk-crates\/psm-0\.1\.32\)/);
    expect(demo.cargo(["build", "--release", "--locked", "-q"]).stderr).not.toContain("Kandelo:");
  });

  it("grows the stack through stacker and psm", async () => {
    const result = await runCentralizedProgram({
      programPath: demo.program,
      argv: [RUST_STACKER_DEMO_GUEST_PATH],
      useDefaultRootfs: false,
      timeout: 120_000,
    });
    const dump = `exit=${result.exitCode}\nstdout=${result.stdout}\nstderr=${result.stderr}`;
    expect(result.exitCode, dump).toBe(0);
    expect(result.stdout, dump).toContain("grow=7 depth(300)=18");
    expect(result.stdout, dump).toContain("STACKER DEMO OK");
  });
});
