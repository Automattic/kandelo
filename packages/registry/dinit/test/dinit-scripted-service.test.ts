import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { ABI_VERSION } from "../../../../host/src/generated/abi";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import type { HostDiagnostic } from "../../../../host/src/shared/host-diagnostic";
import { NodeComputer, internals } from "../../../../host/src/owner/node/computer";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import {
  ensureDirRecursive,
  writeVfsBinary,
  writeVfsFile,
} from "../../../../images/vfs/lib/image-helpers";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";
import { addDinitInit } from "../../../../images/vfs/scripts/dinit-image-helpers";

const dinitBinary = tryResolveBinary("programs/dinit/dinit.wasm");
const dinitctlBinary = tryResolveBinary("programs/dinit/dinitctl.wasm");
const coreutilsBinary = tryResolveBinary("programs/coreutils/coreutils.wasm");
const hasArtifacts = !!dinitBinary && !!dinitctlBinary && !!coreutilsBinary;

async function createScriptedServiceImage(
  createdBy: string,
  malformedRestart = false,
): Promise<Uint8Array> {
  // The producer that writes every shipped image. A service image this test
  // boots a kernel from should be the kind of image a kernel meets.
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(32 * 1024 * 1024);
  for (const dir of ["/bin", "/var", "/home", "/root", "/srv"]) {
    ensureDirRecursive(fs, dir);
  }
  writeVfsBinary(
    fs,
    "/bin/true",
    new Uint8Array(readFileSync(coreutilsBinary!)),
  );
  addDinitInit(fs, [{
    name: "one-shot",
    type: "scripted",
    command: "/bin/true",
    restart: false,
  }]);
  if (malformedRestart) {
    writeVfsFile(
      fs,
      "/etc/dinit.d/one-shot",
      "type = scripted\ncommand = /bin/true\nrestart = banana\n",
    );
  }
  return fs.saveImage({
    metadata: {
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy,
    },
  });
}

describe.skipIf(!hasArtifacts)("dinit supervisor", () => {
  it(
    "completes a scripted service without aborting",
    { timeout: 30_000 },
    async () => {
      const dinitBytes = readFileSync(dinitBinary!);
      expect(dinitBytes.includes(Buffer.from("kandelo_fork_state"))).toBe(true);

      const image = await createScriptedServiceImage(
        "dinit scripted-service integration test",
      );

      let stdout = "";
      let stderr = "";
      const diagnostics: HostDiagnostic[] = [];
      const events: Array<{
        kind: "spawn" | "exec" | "exit";
        pid: number;
        ppid?: number;
        exitStatus?: number;
      }> = [];
      const stdoutDecoder = new TextDecoder();
      const stderrDecoder = new TextDecoder();
      const host = new NodeComputer({
        onStdout: (_pid, data) => {
          stdout += stdoutDecoder.decode(data, { stream: true });
        },
        onStderr: (_pid, data) => {
          stderr += stderrDecoder.decode(data, { stream: true });
        },
        onHostDiagnostic: (diagnostic) => diagnostics.push(diagnostic),
      }, {
        onProcessEvent: (event) => events.push(event),
      });

      await host.start({ from: image });
      let dinitPid = -1;
      let dinitExit: Promise<number> | undefined;
      try {
        const program = dinitBytes.buffer.slice(
          dinitBytes.byteOffset,
          dinitBytes.byteOffset + dinitBytes.byteLength,
        ) as ArrayBuffer;
        dinitExit = host.spawn(
          program,
          ["/sbin/dinit", "--container", "-p", "/run/kandelo-services/dinitctl", "boot"],
          {
            cwd: "/",
            stdin: new Uint8Array(),
          },
        ).then(({ pid, exit }) => {
          dinitPid = pid;
          return exit;
        });

        await expect.poll(
          () => stdout,
          { timeout: 10_000, interval: 50 },
        ).toContain("[  OK  ] one-shot");
        const socket = await internals(host).statVfsPath("/run/kandelo-services/dinitctl");
        expect((socket?.mode ?? 0) & 0o170000).toBe(0o140000);

        // A successful scripted service means dinit launched the helper, reaped
        // its zero exit status, and stayed alive as supervisor.
        //
        // Simple services take dinit's posix_spawn fast path (patch 0002), which
        // fuses fork+exec via the kernel's vfork route: the child is BORN
        // executing the helper, so we observe a spawn (ppid == dinit) and a zero
        // exit, but NO separate "exec" event — there is no prior image to
        // replace, which matches how posix_spawn behaves on any OS. (A service
        // that did not qualify for the fast path would fall back to
        // fork()+execvp() and additionally emit an "exec" event.)
        //
        // Reaping the child's SIGCHLD without std::terminate is the Wasm SjLj
        // behavior guarded by patch 0001: leaving dasynq's pselect pull_events()
        // noexcept makes the SjLj transfer reach std::terminate on SIGCHLD.
        expect(events).toEqual(expect.arrayContaining([
          expect.objectContaining({ kind: "spawn", ppid: dinitPid }),
          expect.objectContaining({ kind: "exit", exitStatus: 0 }),
        ]));
        expect((await internals(host).enumProcs()).some(({ pid }) => pid === dinitPid))
          .toBe(true);
        expect(stderr).not.toContain("libc++abi: terminating");
        expect(diagnostics).toEqual([]);
      } finally {
        await host.destroy().catch(() => {});
        void dinitExit?.catch(() => {});
      }
    },
  );

  it(
    "reports malformed service settings through dinit's C++ catch path",
    { timeout: 20_000 },
    async () => {
      const image = await createScriptedServiceImage(
        "dinit malformed-service integration test",
        true,
      );
      const result = await runCentralizedProgram({
        programPath: dinitBinary!,
        argv: ["/sbin/dinit", "--container", "-p", "/run/kandelo-services/dinitctl", "boot"],
        rootfsImage: image,
        timeout: 10_000,
      });

      expect(result.exitCode).toBe(0);
      expect(result.stdout).toContain("Error in service description for 'one-shot'");
      expect(result.stdout).toContain("restart must be one of");
      expect(result.stderr).toBe("");
      expect(result.hostDiagnostics).toEqual([]);
    },
  );
});
