/**
 * Guest image and command line for the chunked upstream dEQP runners
 * (Node: host/test/graphics-cts/node-suite.cts-run.ts; browser:
 * apps/browser-demos/test/graphics-cts-suite.run.ts). Both hosts run the
 * same normally packaged executable, data and kernel.
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { resolveBinary } from "../../host/src/binary-resolver";
import { extractZipEntry, parseZipCentralDirectory } from "../../host/src/vfs/zip";
import { ensureDirRecursive, writeVfsBinary } from "../../host/src/vfs/image-helpers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { CTS_SUITES, stackSpec } from "./cts-plan.mjs";

export type CtsStack = "legacy" | "kgpu";

export const CTS_CASELIST_PATH = "/tmp/caselist.txt";
export const CTS_QPA_PATH = "/tmp/result.qpa";
/** A chunk's QPA is read whole; larger logs are an infrastructure failure. */
export const CTS_QPA_MAX_BYTES = 64 * 1024 * 1024;

export type CtsGuest = {
  suite: "gles2" | "egl";
  stack: CtsStack;
  image: Uint8Array;
  kernel: Uint8Array;
  /** The kgpu GPU worker's executor; only the kgpu stack has one. */
  gpuExecutor?: Uint8Array;
  guestPath: string;
  artifacts: Record<string, string>;
};

/** The memory-group budget for the kgpu stack, in 64 KiB pages: the
 * protocol's ceiling (MEMORY_GROUP_MAXIMUM_PAGES, 1 GiB), which is also
 * the dEQP executables' own declared memory maximum, so the group can back
 * everything an executable may grow to. */
export const CTS_KGPU_GROUP_PAGES = 16384;

const sha = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

/** Upstream arguments. `--deqp-visibility=hidden` is required: the Kandelo
 * GBM platform has no visible window or KMS presentation service, so the
 * default `windowed` visibility makes every window case NotSupported
 * (packages/registry/graphics-cts/src/tcuKandeloPlatform.cpp). The case list
 * is one path per line, which dEQP accepts for --deqp-caselist-file. */
export function ctsArguments(suite: "gles2" | "egl", stack: CtsStack = "legacy"): string[] {
  const common = [`--deqp-caselist-file=${CTS_CASELIST_PATH}`, "--deqp-archive-dir=/cts",
    `--deqp-log-filename=${CTS_QPA_PATH}`];
  if (stack === "kgpu" && suite === "egl") {
    // dEQP-EGL on graphics-cts-kgpu's GBM display and window factories
    // (tcuKandeloSurfacelessPlatform.cpp), which the runner backs with a
    // kgpu display machine (ctsNeedsKgpuDisplay). A gbm_surface is never on
    // a screen, so the windows are hidden.
    return ["deqp-egl", ...common, "--deqp-egl-display-type=gbm", "--deqp-egl-window-type=gbm",
      "--deqp-visibility=hidden"];
  }
  if (stack === "kgpu") {
    // GLES2 on the kgpu platform's default, surfaceless display, which has
    // pbuffers only, so every render context is a pbuffer of the driver's
    // RGBA8888, depth 24, stencil 8 config.
    return ["deqp-gles2", ...common, "--deqp-surface-type=pbuffer", "--deqp-gl-config-name=rgba8888d24s8ms0"];
  }
  return [suite === "gles2" ? "deqp-gles2" : "deqp-egl", common[0], "--deqp-visibility=hidden", ...common.slice(1)];
}

/** Whether a run needs a kgpu display machine (Rust GPU slice 5 ruling G1):
 * dEQP-EGL on kgpu makes GBM windows, whose frames are kgpu BOs the driver
 * renders into only on such a machine (G9). Elsewhere a GPU BO is an
 * old-stack one, which a kgpu window cannot use. */
export function ctsNeedsKgpuDisplay(suite: "gles2" | "egl", stack: CtsStack): boolean {
  return stack === "kgpu" && suite === "egl";
}

export function ctsCaselist(cases: readonly string[]): Uint8Array {
  return new TextEncoder().encode(cases.join("\n") + "\n");
}

/** The SDK's memory-group conversion of an ordinary executable
 * (sdk/bin/wasm32posix-shared-memory), as any grouped program is made. */
function groupedProgram(path: string): Uint8Array {
  const root = resolve(import.meta.dirname, "../..");
  mkdirSync(join(root, ".scratch"), { recursive: true });
  const dir = mkdtempSync(join(root, ".scratch/cts-kgpu-grouped-"));
  try {
    const out = join(dir, "deqp.grouped.wasm");
    execFileSync(join(root, "sdk/bin/wasm32posix-shared-memory"), [path, "-o", out], { stdio: "pipe" });
    return readFileSync(out);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export async function buildCtsGuest(suite: "gles2" | "egl", stack: CtsStack = "legacy"): Promise<CtsGuest> {
  const spec = CTS_SUITES[suite];
  const stackInfo = stackSpec(stack, suite);
  const kgpu = stack === "kgpu" ? stackInfo as { programs: Record<string, string>; data: string } : undefined;
  const ordinary = readFileSync(resolveBinary(kgpu ? kgpu.programs[suite] : spec.program));
  const program = kgpu ? groupedProgram(resolveBinary(kgpu.programs[suite])) : ordinary;
  const kernel = readFileSync(resolveBinary("kernel.wasm"));
  const gpuExecutor = kgpu ? readFileSync(resolveBinary("kandelo_gpu_executor32.wasm")) : undefined;
  const image = KandeloImageFs.create();
  image.setImageCapacity(16 * 1024 * 1024);
  for (const path of ["/bin", "/tmp", "/cts"]) ensureDirRecursive(image, path);
  writeVfsBinary(image, spec.guestPath, program, 0o755);
  const artifacts: Record<string, string> = { program: sha(program), kernel: sha(kernel) };
  if (kgpu) Object.assign(artifacts, { ordinaryProgram: sha(ordinary), gpuExecutor: sha(gpuExecutor!) });
  if (suite === "gles2") {
    // The data archive is rooted at gles2/; dEQP reads it through the normal
    // VFS under --deqp-archive-dir, exactly as in the bounded GLES2 runner.
    const data = readFileSync(resolveBinary(kgpu ? kgpu.data : "programs/wasm32/graphics-cts/data.zip"));
    artifacts.data = sha(data);
    const entries = parseZipCentralDirectory(data);
    if (entries.length >= 5000 || entries.reduce((sum, entry) => sum + entry.uncompressedSize, 0) >= 8 * 1024 * 1024) {
      throw new Error("CTS data archive exceeds its bounds");
    }
    const names = new Set<string>();
    for (const entry of entries) {
      const parts = entry.fileName.split("/");
      if (parts[0] !== "gles2" || parts.some(part => part === ".." || part === ".")
          || entry.fileName.includes("\\") || entry.isSymlink || names.has(entry.fileName)) {
        throw new Error(`Invalid CTS data archive member: ${entry.fileName}`);
      }
      names.add(entry.fileName);
      const path = `/cts/${entry.fileName}`;
      if (entry.isDirectory) ensureDirRecursive(image, path);
      else {
        ensureDirRecursive(image, path.slice(0, path.lastIndexOf("/")));
        writeVfsBinary(image, path, extractZipEntry(data, entry), 0o644);
      }
    }
  }
  const bytes = await image.saveImage();
  artifacts.image = sha(bytes);
  return { suite, stack, image: bytes, kernel, gpuExecutor, guestPath: spec.guestPath, artifacts };
}
