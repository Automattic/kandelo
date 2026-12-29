import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";
import { resolveBinary } from "../../../../host/node/src/binary-resolver";
import { NodeKernelHost } from "../../../../host/node/src/node-kernel-host";
import {
  LOCAL_STEPS,
  SKOPEO_ENV,
  SKOPEO_PATH,
  type StepResult,
  copiedFiles,
  createSkopeoImage,
  localProblems,
  probeImage,
} from "./skopeo-image";

// skopeo is a Go program, so these tests exercise the Go SDK's x/sys port,
// the guest filesystem and, when the host is online, DNS, TLS and HTTP
// through the kernel. skopeo-browser.spec.ts runs the same local scenario
// on the browser hosts.

// The OCI index `brew pr-pull` uploaded for ncurses 6.6-1, addressed by
// digest so the bytes cannot change.
const PUBLIC_IMAGE =
  "docker://ghcr.io/homebrew/core/ncurses@sha256:153a563573aaadd5fc1bf871f9d6c076bb4586befae322bbf16910cf31ef9729";
const HOST_REACHES_REGISTRY = await fetch("https://ghcr.io/v2/", {
  signal: AbortSignal.timeout(5_000),
}).then(() => true, () => false);

describe("skopeo package", () => {
  it("inspects and copies an OCI layout in the guest filesystem", async () => {
    const probe = probeImage();
    const decoder = new TextDecoder();
    let stdout = "";
    let stderr = "";
    const host = new NodeKernelHost({
      rootfsImage: await createSkopeoImage(probe),
      onStdout: (_, bytes) => { stdout += decoder.decode(bytes); },
      onStderr: (_, bytes) => { stderr += decoder.decode(bytes); },
    });
    try {
      await host.init();
      const steps: StepResult[] = [];
      for (const argv of LOCAL_STEPS) {
        stdout = "";
        stderr = "";
        const process = await host.spawnFromVfs(SKOPEO_PATH, argv, { env: SKOPEO_ENV });
        steps.push({ argv, status: await process.exit, stdout, stderr });
      }
      const files: Record<string, Uint8Array | null> = {};
      for (const path of copiedFiles(probe)) files[path] = await host.readFileFromVfs(path);
      expect(localProblems(probe, steps, files)).toEqual([]);
    } finally {
      await host.destroy();
    }
  }, 240_000);

  it.skipIf(!HOST_REACHES_REGISTRY)(
    "reads a public registry manifest over HTTPS by digest",
    async () => {
      // Name resolution goes through the kernel's resolver and TLS verifies
      // against the rootfs image's CA bundle.
      const { stdout, stderr, exitCode } = await runCentralizedProgram({
        programPath: resolveBinary("programs/skopeo/skopeo.wasm"),
        argv: ["skopeo", "inspect", "--raw", PUBLIC_IMAGE],
        env: ["HOME=/tmp"],
        enableTcpNetwork: true,
        timeout: 120_000,
      });
      expect(stderr).toBe("");
      expect(exitCode).toBe(0);
      const digest = createHash("sha256").update(stdout).digest("hex");
      expect(`sha256:${digest}`).toBe(PUBLIC_IMAGE.split("@")[1]);
      const index = JSON.parse(stdout);
      expect(index.schemaVersion).toBe(2);
      expect(index.manifests.length).toBeGreaterThan(0);
    },
    240_000,
  );
});
