/**
 * Browser runner for SQLite's upstream Tcl-based testfixture suite.
 *
 * Exposes window.__runSqliteTest("select1.test", timeoutMs) for Playwright.
 */
import { BrowserKernel } from "@host/browser-kernel-host";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { writeVfsFile } from "@host/vfs/image-helpers";
import { restoreVerifiedImageForBuild } from "../../lib/kernel-owned-boot";
import { finalizeKernelOwnedImage, settleWebKitReclaim } from "../../lib/kernel-owned-boot";
import {
  patchTestrunnerForKandelo,
  testrunnerPlatformShim,
} from "./testrunner-patch";
import { stageRawVfsSourceImage, type StagedSourceImage } from "../kandelo/kernel-host/opfs-source-image";
import kernelWasmUrl from "@kernel-wasm?url";

const SQLITE_MEMORY_IMAGE_CAPACITY = 512 * 1024 ** 2;
// SQLite's full suite includes an external sort with 2.2 GB of payload.
// Allow room for the input runs, merged runs, and filesystem metadata.
const SQLITE_FILE_IMAGE_CAPACITY = 5 * 1024 ** 3;

declare global {
  interface Window {
    __sqliteTestReady: boolean;
    __runSqliteTest: (testFile: string, timeoutMs?: number) => Promise<SqliteTestResult>;
    __runSqliteCommand: (argv: string[], timeoutMs?: number, options?: SqliteRunOptions) => Promise<SqliteTestResult>;
    __sqliteArtifactSnapshot?: (snapshot: SqliteArtifactSnapshot) => void | Promise<void>;
  }
}

interface SqliteRunOptions {
  uid?: number;
  gid?: number;
  fileBacked?: boolean;
}

interface SqliteTestResult {
  test: string;
  exitCode: number;
  stdout: string;
  stderr: string;
  error?: string;
  durationMs: number;
  artifacts?: Array<{
    path: string;
    base64: string;
  }>;
}

interface SqliteArtifactSnapshot {
  durationMs: number;
  artifacts?: SqliteTestResult["artifacts"];
}

let kernelBytes: ArrayBuffer | null = null;
let vfsImageBytes: Uint8Array | null = null;
let testfixtureBytes: ArrayBuffer | null = null;

function readVfsFile(fs: KandeloImageFs, path: string): Uint8Array {
  const st = fs.stat(path);
  const fd = fs.open(path, 0, 0);
  try {
    const out = new Uint8Array(st.size);
    let offset = 0;
    while (offset < out.length) {
      const n = fs.read(fd, out.subarray(offset), null, out.length - offset);
      if (n <= 0) break;
      offset += n;
    }
    return out.slice(0, offset);
  } finally {
    fs.close(fd);
  }
}

function base64Encode(bytes: Uint8Array): string {
  let binary = "";
  const chunkSize = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    const chunk = bytes.subarray(offset, offset + chunkSize);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

async function collectArtifactsFromKernel(
  kernel: BrowserKernel,
): Promise<SqliteTestResult["artifacts"]> {
  const artifacts: NonNullable<SqliteTestResult["artifacts"]> = [];
  for (const path of [
    "/var/lib/kandelo-tests/sqlite/testrunner.db",
    "/var/lib/kandelo-tests/sqlite/testrunner.db-journal",
    "/var/lib/kandelo-tests/sqlite/testrunner.db-shm",
    "/var/lib/kandelo-tests/sqlite/testrunner.db-wal",
    "/var/lib/kandelo-tests/sqlite/testrunner.log",
    "/var/lib/kandelo-tests/sqlite/testrunner_build.log",
  ]) {
    // The kernel owns the VFS; read result files back over the RPC bridge.
    const bytes = await kernel.readFileFromVfs(path);
    if (bytes) artifacts.push({ path, base64: base64Encode(bytes) });
  }
  return artifacts.length > 0 ? artifacts : undefined;
}

function installTestrunnerPatches(fs: KandeloImageFs): void {
  const runnerPath = "/var/lib/kandelo-tests/sqlite/test/testrunner.tcl";
  const decoder = new TextDecoder();
  const runner = decoder.decode(readVfsFile(fs, runnerPath));
  writeVfsFile(fs, runnerPath, patchTestrunnerForKandelo(runner), 0o644);

  writeVfsFile(fs, "/var/lib/kandelo-tests/sqlite/kandelo-testrunner.tcl", [
    testrunnerPlatformShim,
    "set argv0 test/testrunner.tcl",
    "source $argv0",
    "",
  ].join("\n"), 0o644);
}

async function createFs(maxByteLength = SQLITE_MEMORY_IMAGE_CAPACITY): Promise<KandeloImageFs> {
  if (!vfsImageBytes) throw new Error("SQLite test VFS image not loaded");
  // WHY: chmod and Tcl patching mutate imported state before the worker sees
  // it, so a forged sealed cohort must fail before either operation.
  const fs = await restoreVerifiedImageForBuild(vfsImageBytes, { maxByteLength });
  fs.chmod("/var/lib/kandelo-tests/sqlite", 0o777);
  fs.chmod("/tmp", 0o777);
  try {
    fs.chmod("/var/lib/kandelo-tests/sqlite/testdir", 0o777);
  } catch {}
  return fs;
}

function sqliteSyscallLogPtrWidth(): 4 | 8 | undefined {
  const value = import.meta.env.VITE_SQLITE_BROWSER_SYSCALL_LOG_PTR_WIDTH;
  if (value === "4") return 4;
  if (value === "8") return 8;
  return undefined;
}

async function init() {
  const [kernelBuf, imageBuf] = await Promise.all([
    fetch(kernelWasmUrl).then((r) => {
      if (!r.ok) throw new Error(`kernel fetch failed: ${r.status}`);
      return r.arrayBuffer();
    }),
    fetch("/sqlite-test.kandelo-disk").then((r) => {
      if (!r.ok) {
        throw new Error(
          `sqlite-test.kandelo-disk not found (${r.status}). Run: bash images/vfs/scripts/build-sqlite-test-vfs-image.sh`,
        );
      }
      return r.arrayBuffer();
    }),
  ]);

  kernelBytes = kernelBuf;
  vfsImageBytes = new Uint8Array(imageBuf);
  const fs = await createFs();
  const fixture = readVfsFile(fs, "/usr/bin/testfixture");
  testfixtureBytes = new ArrayBuffer(fixture.byteLength);
  new Uint8Array(testfixtureBytes).set(fixture);

  async function runSqlite(argv: string[], label: string, timeoutMs = 180_000, options: SqliteRunOptions = {}): Promise<SqliteTestResult> {
    const start = performance.now();
    let stdout = "";
    let stderr = "";
    let lastProgressLogMs = 0;
    const appendStdout = (text: string) => {
      stdout += text;
      const now = performance.now();
      if (now - lastProgressLogMs < 5000) return;
      lastProgressLogMs = now;
      const lines = stdout.split(/\r|\n/).map((line) => line.trim()).filter(Boolean);
      const line = lines.at(-1);
      if (line) console.info(`[sqlite-progress] ${line}`);
    };
    // Assemble the test image in a transient build FS, then hand ownership to
    // the kernel worker (kernelOwnedFs) so the main thread holds no VFS
    // SharedArrayBuffer across the per-test loop (Safari OOM fix).
    const buildFs = await createFs(options.fileBacked ? SQLITE_FILE_IMAGE_CAPACITY : SQLITE_MEMORY_IMAGE_CAPACITY);
    if (argv[1] === "kandelo-testrunner.tcl") {
      installTestrunnerPatches(buildFs);
    }
    const vfsImage = await finalizeKernelOwnedImage(buildFs);
    const kernel = new BrowserKernel({
      kernelOwnedFs: true,
      maxWorkers: 4,
      enableSyscallLog: import.meta.env.VITE_SQLITE_BROWSER_SYSCALL_LOG === "1",
      syscallLogPtrWidth: sqliteSyscallLogPtrWidth(),
      onStdout: (data) => { appendStdout(new TextDecoder().decode(data)); },
      onStderr: (data) => { stderr += new TextDecoder().decode(data); },
    });
    const readArtifacts = () => collectArtifactsFromKernel(kernel);
    const publishArtifactSnapshot = () => {
      const sink = window.__sqliteArtifactSnapshot;
      if (!sink) return;
      void readArtifacts()
        .then((artifacts) => sink({
          durationMs: Math.round(performance.now() - start),
          artifacts,
        }))
        .catch(() => {});
    };
    const artifactTimer = window.setInterval(publishArtifactSnapshot, 5000);

    let stagedImage: StagedSourceImage | undefined;
    try {
      if (options.fileBacked) {
        stagedImage = await stageRawVfsSourceImage(new Response(vfsImage.slice()), () => {});
        // The official runner owns an isolated browser context for this boot.
        // Temporary test I/O uses the file-backed volume without a redo journal.
        const name = `sqlite-tests-${crypto.randomUUID()}`;
        await kernel.initFromOpfsImage({
          kernelWasm: kernelBytes!,
          vfsImageFile: stagedImage.file,
          integrity: stagedImage.integrity,
          persistentComputerName: name,
          experimentalResizablePersistenceName: name,
          kifsUpgradeProfile: "development",
          journalEnabled: false,
        });
        if (kernel.getRootfsFormatVersion() !== 3 || kernel.getRootfsJournalEnabled()) {
          throw new Error("SQLite requires a file-backed KIFS v3 test volume without a redo journal");
        }
        console.info("[sqlite-storage] KIFS v3 on OPFS");
      } else {
        await kernel.initFromImage({ kernelWasm: kernelBytes!, vfsImage });
      }
      const textDecoder = new TextDecoder();
      const exitCode = await Promise.race([
        kernel.spawn(testfixtureBytes!, argv, {
          cwd: "/var/lib/kandelo-tests/sqlite",
          uid: options.uid,
          gid: options.gid,
          env: [
            "HOME=/tmp",
            "TMPDIR=/tmp",
            "TCL_LIBRARY=/usr/lib/tcl8.6",
            "PATH=/usr/bin:/bin",
          ],
          pty: true,
          stdin: new Uint8Array(0),
          onStarted: (pid) => {
            kernel.onPtyOutput(pid, (data) => {
              appendStdout(textDecoder.decode(data));
            });
          },
        }),
        new Promise<number>((_, reject) =>
          setTimeout(() => reject(new Error("TIMEOUT")), timeoutMs),
        ),
      ]);
      return {
        test: label,
        exitCode,
        stdout,
        stderr,
        durationMs: Math.round(performance.now() - start),
        artifacts: await readArtifacts(),
      };
    } catch (err: any) {
      const message = err?.message || String(err);
      return {
        test: label,
        exitCode: -1,
        stdout,
        stderr,
        error: message.includes("TIMEOUT") ? "TIMEOUT" : message,
        durationMs: Math.round(performance.now() - start),
        artifacts: await readArtifacts(),
      };
    } finally {
      window.clearInterval(artifactTimer);
      publishArtifactSnapshot();
      await kernel.destroy().catch(() => {});
      await stagedImage?.remove();
      await settleWebKitReclaim();
    }
  }

  window.__runSqliteTest = async (testFile: string, timeoutMs = 180_000) => {
    return runSqlite(["testfixture", `test/${testFile}`], testFile, timeoutMs);
  };

  window.__runSqliteCommand = async (argv: string[], timeoutMs = 180_000, options: SqliteRunOptions = {}) => {
    return runSqlite(argv, argv.join(" "), timeoutMs, options);
  };

  window.__sqliteTestReady = true;
  document.getElementById("status")!.textContent = "Ready";
}

init().catch((err) => {
  console.error(err);
  document.getElementById("status")!.textContent = `Error: ${err?.message || err}`;
});
