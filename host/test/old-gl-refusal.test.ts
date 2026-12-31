/**
 * A program built before the Rust GPU switch, against the C libEGL and
 * libGLESv2 the SDK then shipped, issues the old GL stack's requests. The
 * kernel answers each with ENODEV and one kmsg line per process
 * (`dri::old_gl` in runtime-core), so such a program fails cleanly: no
 * hang, no kernel fault, no fake success. It runs the frozen pre-switch
 * binary (`fixtures/frozen/README.md`) both ordinary and in a memory group.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../images/vfs/scripts/vfs-image-helpers";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { sharedMemoryProgramPath } from "../src/program/shared-memory-program";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "./support/memory-group";

const repository = fileURLToPath(new URL("../../", import.meta.url));
const FROZEN = fileURLToPath(new URL("./fixtures/frozen/old-stack-gl-context.wasm", import.meta.url));
/** The hash `fixtures/frozen/README.md` records for the frozen binary. */
const FROZEN_SHA256 = "19bd6c11c062ffd11ca00c3db31b1c2af8143c0aac69408bcf82484154ac7f91";
const PROGRAM = "/bin/old-stack-gl-context";
const REFUSAL = "old-stack GL request refused: the Rust GPU switch removed it; "
  + "relink against the SDK's libEGL/libGLESv2";
const FIXTURE_SETUP_TIMEOUT_MS = 300_000;

/** An image holding the frozen program, its memory-group module where the
 * resolver installs one, and toybox's dmesg. */
function refusalImage(ordinary: Uint8Array): Promise<Uint8Array> {
  const scratch = mkdtempSync(join(tmpdir(), "kandelo-old-gl-image-"));
  const fs = KandeloImageFs.create();
  try {
    const grouped = join(scratch, "program.grouped.wasm");
    execFileSync(join(repository, "sdk/bin/wasm32posix-shared-memory"), [FROZEN, "-o", grouped],
      { cwd: repository, stdio: "pipe", timeout: FIXTURE_SETUP_TIMEOUT_MS });
    fs.mkdir("/bin", 0o755);
    fs.mkdir("/tmp", 0o1777);
    fs.writeFile(PROGRAM, ordinary, 0o755);
    fs.writeFile("/bin/dmesg", readFileSync(resolveBinary("programs/toybox/dmesg.wasm")), 0o755);
    const variant = sharedMemoryProgramPath(createHash("sha256").update(ordinary).digest("hex"));
    ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf("/")));
    fs.writeFile(variant, readFileSync(grouped), 0o755);
    return fs.saveImage();
  } finally {
    fs.reset();
    rmSync(scratch, { recursive: true, force: true });
  }
}

describe("old-stack GL after the Rust GPU switch", () => {
  let rootfsImage: Uint8Array;

  beforeAll(async () => {
    const ordinary = new Uint8Array(readFileSync(FROZEN));
    // A frozen fixture is checked against its pinned artifact.
    expect(createHash("sha256").update(ordinary).digest("hex")).toBe(FROZEN_SHA256);
    // A cold checkout builds the SDK's memory-group tools during conversion.
    rootfsImage = await refusalImage(ordinary);
  }, FIXTURE_SETUP_TIMEOUT_MS);

  it("frozen_old_stack_program_fails_cleanly", async () => {
    const decoder = new TextDecoder();
    const stdout = new Map<number, string>();
    const stderr = new Map<number, string>();
    const append = (streams: Map<number, string>) => (pid: number, bytes: Uint8Array) => {
      streams.set(pid, (streams.get(pid) ?? "") + decoder.decode(bytes));
    };
    const host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStdout: append(stdout),
      onStderr: append(stderr),
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    try {
      await host.start({ from: rootfsImage });
      const pids: number[] = [];
      for (const backend of ["ordinary", "memory-group"] as const) {
        const started = Date.now();
        const run = await internals(host).spawn(PROGRAM, [PROGRAM],
          backend === "memory-group" ? { memoryGroup: DISPLAY_GROUP } : {});
        const status = await run.exit;
        expect(Date.now() - started, backend).toBeLessThan(30_000);
        // libEGL reports the refused GLIO_INIT and eglInitialize fails: the
        // program's own failure exit, not a signal or a hang.
        expect(status, `${backend}: ${stderr.get(run.pid)}`).toBe(1);
        expect(stderr.get(run.pid)).toContain("GLIO_INIT(op_version=18) failed: errno=19");
        expect(stdout.get(run.pid) ?? "").toBe("");
        pids.push(run.pid);
      }
      // The kernel still serves processes, and its log holds one refusal
      // per process and no fault.
      const dmesg = await host.spawn("/bin/dmesg", ["dmesg", "-r"]);
      expect(await dmesg.exit).toBe(0);
      const log = stdout.get(dmesg.pid) ?? "";
      for (const pid of pids) {
        expect(log.split(`${REFUSAL} (pid ${pid})`), log).toHaveLength(2);
      }
      expect(log).not.toMatch(/fatal|panic|trap|killed by signal/i);
    } finally {
      await host.destroy();
    }
  }, 120_000);
});
