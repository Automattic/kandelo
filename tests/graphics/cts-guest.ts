/**
 * Guest image and command line for the chunked upstream dEQP runners
 * (Node: host/test/graphics-cts/node-suite.cts-run.ts; browser:
 * apps/browser-demos/test/graphics-cts-suite.run.ts). Both hosts run the
 * same normally packaged executable, data and kernel.
 */
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { resolveBinary } from "../../host/src/binary-resolver";
import { sharedMemoryProgramPath } from "../../host/src/shared-memory-program";
import { extractZipEntry, parseZipCentralDirectory } from "../../host/src/vfs/zip";
import { ensureDirRecursive, writeVfsBinary } from "../../host/src/vfs/image-helpers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { CTS_SUITES, stackSpec } from "./cts-plan.mjs";

export type CtsStack = "legacy" | "kgpu";

export const CTS_CASELIST_PATH = "/tmp/caselist.txt";
export const CTS_QPA_PATH = "/tmp/result.qpa";
/** A chunk's QPA is read whole; larger logs are an infrastructure failure. */
export const CTS_QPA_MAX_BYTES = 64 * 1024 * 1024;

/** How dEQP-GLES2 renders on the kgpu stack (Rust GPU slice 6 Open
 * decision 4): hidden GBM windows by default, or with
 * `KANDELO_CTS_KGPU_SURFACE=pbuffer` the slice 5 pbuffers, for comparison
 * runs. dEQP-EGL chooses its own surfaces per case. */
export type CtsKgpuSurface = "window" | "pbuffer";

export function ctsKgpuSurface(env: Record<string, string | undefined> = process.env): CtsKgpuSurface {
  const value = env.KANDELO_CTS_KGPU_SURFACE ?? "window";
  if (value !== "window" && value !== "pbuffer") {
    throw new Error(`KANDELO_CTS_KGPU_SURFACE must be "window" or "pbuffer", not ${JSON.stringify(value)}`);
  }
  return value;
}

/** A kgpu run whose dEQP process did not run grouped: no verdict of it
 * may be counted (slice 6 review focus 5). */
export class CtsInfrastructureError extends Error {
  override name = "CtsInfrastructureError";
}

/** The runner's check after each kgpu launch: the machine has a memory
 * group and the launched process is a participant
 * (`getMemoryGroupUsage()`, taken right after the spawn, while dEQP is
 * still starting). The kgpu machine runs nothing else, so the participant
 * is the dEQP process. Without this an ordinary launch of the ordinary
 * executable could report cases as if they had run on kgpu. */
export function assertCtsGroupParticipant(stack: CtsStack,
  usage: { admission: { processes: number } } | null | undefined): void {
  if (stack !== "kgpu") return;
  if (!usage) throw new CtsInfrastructureError("kgpu CTS: the machine has no memory group, so dEQP did not run grouped");
  if (!(usage.admission.processes >= 1)) {
    throw new CtsInfrastructureError("kgpu CTS: the launched dEQP process is not a memory-group participant");
  }
}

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
export function ctsArguments(suite: "gles2" | "egl", stack: CtsStack = "legacy",
  surface: CtsKgpuSurface = stack === "kgpu" ? ctsKgpuSurface() : "window"): string[] {
  const common = [`--deqp-caselist-file=${CTS_CASELIST_PATH}`, "--deqp-archive-dir=/cts",
    `--deqp-log-filename=${CTS_QPA_PATH}`];
  // graphics-cts-kgpu's GBM display and window factories
  // (tcuKandeloSurfacelessPlatform.cpp), which the runner backs with a kgpu
  // display machine (ctsNeedsKgpuDisplay). A gbm_surface is never on a
  // screen, so the windows are hidden.
  const gbm = ["--deqp-egl-display-type=gbm", "--deqp-egl-window-type=gbm", "--deqp-visibility=hidden"];
  if (stack === "kgpu" && suite === "egl") return ["deqp-egl", ...common, ...gbm];
  if (stack === "kgpu" && surface === "pbuffer") {
    // The slice 5 arguments: the platform's default, surfaceless display,
    // which has pbuffers only, so every render context is a 512x512
    // pbuffer (upstream's offscreen default) of the driver's RGBA8888,
    // depth 24, stencil 8 config.
    return ["deqp-gles2", ...common, "--deqp-surface-type=pbuffer", "--deqp-gl-config-name=rgba8888d24s8ms0"];
  }
  if (stack === "kgpu") {
    // Hidden GBM windows (slice 6 Open decision 4), so every rendering
    // case draws into the default framebuffer of a window, which the
    // driver renders y-flipped into kgpu BOs (slice 5 ruling G9). The
    // config is the GBM display's RGBA8888, depth 24, stencil 8 one (EGL
    // config ID 3, native visual DRM_FORMAT_ARGB8888). The size is the
    // slice 5 pbuffers', so a difference from that record comes from the
    // surface, not from a smaller render target (the platform's default
    // window is 256x256).
    return ["deqp-gles2", ...common, ...gbm, "--deqp-surface-type=window", "--deqp-gl-config-name=rgba8888d24s8ms0",
      "--deqp-surface-width=512", "--deqp-surface-height=512"];
  }
  return [suite === "gles2" ? "deqp-gles2" : "deqp-egl", common[0], "--deqp-visibility=hidden", ...common.slice(1)];
}

/** Whether a run needs a kgpu display machine (Rust GPU slice 5 ruling G1):
 * every kgpu run does (slice 6 ruling H8). dEQP-EGL and dEQP-GLES2 make
 * GBM windows, whose frames are kgpu BOs the driver renders into only on
 * such a machine (G9); elsewhere a GPU BO is an old-stack one, which a
 * kgpu window cannot use. */
export function ctsNeedsKgpuDisplay(_suite: "gles2" | "egl", stack: CtsStack): boolean {
  return stack === "kgpu";
}

export function ctsCaselist(cases: readonly string[]): Uint8Array {
  return new TextEncoder().encode(cases.join("\n") + "\n");
}

/** A package's grouped output: the `shared_memory_from` ZIP the resolver
 * derives with the SDK translator, holding exactly `program.wasm`. */
function groupedOutput(archive: Uint8Array): Uint8Array {
  const entries = parseZipCentralDirectory(archive);
  if (entries.length !== 1 || entries[0]!.fileName !== "program.wasm" || entries[0]!.isDirectory) {
    throw new Error("A grouped CTS output must hold exactly program.wasm");
  }
  return extractZipEntry(archive, entries[0]!);
}

export async function buildCtsGuest(suite: "gles2" | "egl", stack: CtsStack = "legacy"): Promise<CtsGuest> {
  const spec = CTS_SUITES[suite];
  const stackInfo = stackSpec(stack, suite);
  const kgpu = stack === "kgpu"
    ? stackInfo as { programs: Record<string, string>; grouped: Record<string, string>; data: string } : undefined;
  const program = readFileSync(resolveBinary(kgpu ? kgpu.programs[suite] : spec.program));
  const kernel = readFileSync(resolveBinary("kernel.wasm"));
  const gpuExecutor = kgpu ? readFileSync(resolveBinary("kandelo_gpu_executor32.wasm")) : undefined;
  const image = KandeloImageFs.create();
  image.setImageCapacity(16 * 1024 * 1024);
  for (const path of ["/bin", "/tmp", "/cts"]) ensureDirRecursive(image, path);
  // The ordinary executable at its guest path, which the runner launches.
  writeVfsBinary(image, spec.guestPath, program, 0o755);
  const artifacts: Record<string, string> = { program: sha(program), kernel: sha(kernel) };
  if (kgpu) {
    // kgpu (slice 6 ruling H8): the package's grouped output where the
    // shell composer installs one (sharedMemoryProgramPath, addressed by
    // the ordinary executable's digest), so a memory-group launch of the
    // ordinary path runs it, as in any shipped image. Nothing is converted
    // here.
    const archive = readFileSync(resolveBinary(kgpu.grouped[suite]));
    const grouped = groupedOutput(archive);
    const variant = sharedMemoryProgramPath(sha(program));
    ensureDirRecursive(image, variant.slice(0, variant.lastIndexOf("/")));
    writeVfsBinary(image, variant, grouped, 0o755);
    Object.assign(artifacts, { groupedProgram: sha(grouped), groupedArchive: sha(archive), gpuExecutor: sha(gpuExecutor!) });
  }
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
