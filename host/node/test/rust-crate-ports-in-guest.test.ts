import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { createRustCargoImage, resolveRustCargoArtifacts } from "../../test/fixtures/rust-cargo";
import { rustCompilerEnv } from "../../test/fixtures/rust-compiler";
import {
  exerciseRustCratePorts,
  RUST_CRATE_PORT_FIXTURE_FILES,
  RUST_CRATE_PORT_NOTICES,
  RUST_CRATE_PORT_RECORD,
  RUST_CRATE_PORT_TREE,
} from "../../test/fixtures/rust-crate-ports";
import { rustSourceFixtureFiles } from "../../test/fixtures/rust-native-dependency-source";

// The browser twin is apps/browser-demos/test/rust-crate-ports-in-guest.spec.ts.
const paths = resolveRustCargoArtifacts();
const fixturePath = process.env.KANDELO_GUEST_RUST_CRATE_PORT_FIXTURES;
const available = paths.every(path => path !== null) && fixturePath !== undefined;
if (!available && process.env.KANDELO_REQUIRE_GUEST_CARGO === "1") {
  throw new Error("Build kernel, kandelo-rust-sdk and rust-crate-port-fixtures; set KANDELO_GUEST_RUST_CRATE_PORT_FIXTURES to its ZIP");
}

describe.skipIf(!available)("Rust crate ports inside Kandelo", () => {
  it("builds registry libc and psm as the SDK's ports and switches stacks", async () => {
    const [kernel, bundle] = paths.map(path => readFileSync(path!));
    const files = rustSourceFixtureFiles(readFileSync(fixturePath!), "crate-port",
      RUST_CRATE_PORT_FIXTURE_FILES, 1024);
    const { image, assets } = await createRustCargoImage(bundle!, files);
    const work = mkdtempSync(join(tmpdir(), "kandelo-rust-crate-ports-"));
    const host = new NodeKernelHost({
      rootfsImage: image, rootfsLazyAssets: assets, maxWorkers: 8,
      experimentalResizablePersistencePath: join(work, "journal"),
    });
    try {
      await host.init(Uint8Array.from(kernel!).buffer);
      const { result, record, tree } = await exerciseRustCratePorts(host, rustCompilerEnv);
      expect(result.stdout).toContain("psm stack switches kept 10 marks");
      for (const notice of RUST_CRATE_PORT_NOTICES) expect(result.stderr).toContain(notice);
      for (const row of RUST_CRATE_PORT_RECORD) expect(record).toContain(row);
      for (const shown of RUST_CRATE_PORT_TREE) expect(tree.stdout).toContain(shown);
    } finally {
      await host.destroy();
      rmSync(work, { recursive: true, force: true });
    }
  }, 1_800_000);
});
