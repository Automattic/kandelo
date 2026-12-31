import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { ABI_VERSION } from "../../../../host/src/generated/abi";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { NodeComputer, internals } from "../../../../host/src/owner/node/computer";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive, writeVfsBinary } from "../../../../images/vfs/lib/image-helpers";
import { addDinitInit } from "../../../../images/vfs/scripts/dinit-image-helpers";

const dinitBinary = tryResolveBinary("programs/dinit/dinit.wasm");
const dinitctlBinary = tryResolveBinary("programs/dinit/dinitctl.wasm");
const coreutilsBinary = tryResolveBinary("programs/coreutils/coreutils.wasm");
const hasArtifacts = !!dinitBinary && !!dinitctlBinary && !!coreutilsBinary;
const SOCKET = "/run/kandelo-services/dinitctl";
const DAEMON_SECONDS = 100000;

// Two sites share a scripted service whose stop takes a second. That service
// depends on an internal service and on a long-running process, much as the
// WordPress family image's two sites share php-fpm, which depends on the
// smtp-capture daemon.
async function createSwitchImage(): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(32 * 1024 * 1024);
  for (const dir of ["/bin", "/var", "/home", "/root", "/srv"]) ensureDirRecursive(fs, dir);
  const coreutils = new Uint8Array(readFileSync(coreutilsBinary!));
  writeVfsBinary(fs, "/bin/true", coreutils);
  writeVfsBinary(fs, "/bin/sleep", coreutils);
  addDinitInit(fs, [
    { name: "dependency", type: "internal" },
    { name: "daemon", type: "process", command: `/bin/sleep ${DAEMON_SECONDS}` },
    {
      name: "middle",
      type: "scripted",
      command: "/bin/true",
      dependsOn: ["dependency", "daemon"],
      extra: ["stop-command = /bin/sleep 1"],
    },
    { name: "site-a", type: "internal", dependsOn: ["middle"] },
    { name: "site-b", type: "internal", dependsOn: ["middle"] },
  ], { boot: false });
  return fs.saveImage({
    metadata: { version: 1, kernelAbi: ABI_VERSION, createdBy: "dinit service-switch test" },
  });
}

function programBytes(path: string): ArrayBuffer {
  const bytes = readFileSync(path);
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

describe.skipIf(!hasArtifacts)("dinit service switch", () => {
  it(
    "restarts a shared service's dependencies once when another dependent requires it during its stop",
    { timeout: 60_000 },
    async () => {
      const host = new NodeComputer();
      await host.start({ from: await createSwitchImage() });
      const dinitctl = programBytes(dinitctlBinary!);
      const control = (...args: string[]) =>
        host.spawn(dinitctl, ["dinitctl", "-p", SOCKET, ...args], { cwd: "/", stdin: new Uint8Array() }).then(({ exit }) => exit);
      let dinitExit: Promise<number> | undefined;
      try {
        dinitExit = host.spawn(
          programBytes(dinitBinary!),
          ["/sbin/dinit", "--container", "-p", SOCKET, "site-a"],
          { cwd: "/", stdin: new Uint8Array() },
        ).then(({ exit }) => exit);
        await expect.poll(() => control("is-started", "site-a"), { timeout: 20_000, interval: 200 }).toBe(0);

        // `stop` returns once site-a has stopped. The middle service is still
        // running its one-second stop-command, so starting site-b requires
        // it again before its stop has finished.
        expect(await control("stop", "site-a")).toBe(0);
        const started = await Promise.race([
          control("start", "site-b"),
          new Promise<"timed out">((resolve) => setTimeout(() => resolve("timed out"), 20_000)),
        ]);

        expect(started).toBe(0);
        expect(await control("is-started", "dependency")).toBe(0);
        expect(await control("is-started", "daemon")).toBe(0);
        expect(await control("is-started", "middle")).toBe(0);
        // The daemon's stop was still waiting for middle, so the start returns
        // it to started with the same process instead of launching another.
        const daemons = (await internals(host).enumProcs()).filter(({ cmdline, state }) =>
          cmdline === `/bin/sleep ${DAEMON_SECONDS}` && state !== "Z");
        expect(daemons).toHaveLength(1);
      } finally {
        await host.destroy().catch(() => {});
        void dinitExit?.catch(() => {});
      }
    },
  );
});
