import { execFileSync } from "node:child_process";

import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { runCentralizedProgram } from "./centralized-test-helper";
import {
  buildRustStackerDemo,
  RUST_STACKER_DEMO_GUEST_PATH,
  type RustStackerDemo,
} from "./fixtures/rust-stacker-demo";

// WHY: registry libc has no Kandelo module and registry psm does not move
// Kandelo's stack window, so wasm32posix-cargo builds both as the SDK's
// ports from a private lockfile (sdk/rust/README.md, "SDK-owned crate
// ports"). The browser twin is apps/browser-demos/test/rust-sdk-crates.spec.ts.
function hasToolchain(): boolean {
  for (const tool of ["cargo", "wasm32posix-cc"]) {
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
    expect(demo.lockBefore).toContain('name = "libc"\nversion = "0.2.191"');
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
