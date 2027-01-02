/**
 * Guest image and command line for the chunked upstream dEQP runner
 * (apps/browser-demos/test/graphics-cts-suite.run.ts): the graphics-cts
 * package's executables, their grouped outputs, data and the kernel.
 */
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { resolveBinary } from "../../host/src/shared/binary-resolver";
import { sharedMemoryProgramPath } from "../../host/src/program/shared-memory-program";
import { extractZipEntry, parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { ensureDirRecursive, writeVfsBinary } from "../../images/vfs/lib/image-helpers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { CTS_DATA, CTS_DATA_ROOTS, CTS_SUITES } from "./cts-plan.mjs";

/** A dEQP suite the runner can launch. */
export type CtsSuite = "gles2" | "gles3" | "egl";

export const CTS_CASELIST_PATH = "/tmp/caselist.txt";
/** Where `--deqp-runmode=txt-caselist` writes the case list it reports
 * (upstream's default name, `${packageName}-cases.txt`, under /tmp). */
export function ctsCaselistExportPath(suite: CtsSuite): string {
  return `/tmp/${CTS_SUITES[suite].root}-cases.txt`;
}
export const CTS_QPA_PATH = "/tmp/result.qpa";
/** A chunk's QPA is read whole; larger logs are an infrastructure failure. */
export const CTS_QPA_MAX_BYTES = 64 * 1024 * 1024;

/** How dEQP-GLES2 and dEQP-GLES3 render: hidden GBM windows by default,
 * as a windowed program does, or with `KANDELO_CTS_KGPU_SURFACE=pbuffer`
 * surfaceless pbuffers, for comparison runs. dEQP-EGL chooses its own
 * surfaces per case. */
export type CtsKgpuSurface = "window" | "pbuffer";

export function ctsKgpuSurface(env: Record<string, string | undefined> = process.env): CtsKgpuSurface {
  const value = env.KANDELO_CTS_KGPU_SURFACE ?? "window";
  if (value !== "window" && value !== "pbuffer") {
    throw new Error(`KANDELO_CTS_KGPU_SURFACE must be "window" or "pbuffer", not ${JSON.stringify(value)}`);
  }
  return value;
}

/** A run whose dEQP process did not run grouped: no verdict of it
 * may be counted (slice 6 review focus 5). */
export class CtsInfrastructureError extends Error {
  override name = "CtsInfrastructureError";
}

/** The runner's check after each launch: the computer has a memory
 * group and the launched process is a participant
 * (`getMemoryGroupUsage()`, taken right after the spawn, while dEQP is
 * still starting). The kgpu computer runs nothing else, so the participant
 * is the dEQP process. Without this an ordinary launch of the ordinary
 * executable could report cases as if they had run on kgpu. */
export function assertCtsGroupParticipant(
  usage: { admission: { processes: number } } | null | undefined): void {
  if (!usage) throw new CtsInfrastructureError("kgpu CTS: the computer has no memory group, so dEQP did not run grouped");
  if (!(usage.admission.processes >= 1)) {
    throw new CtsInfrastructureError("kgpu CTS: the launched dEQP process is not a memory-group participant");
  }
}

export type CtsGuest = {
  suite: CtsSuite;
  image: Uint8Array;
  kernel: Uint8Array;
  /** The kgpu GPU worker's executor. */
  gpuExecutor: Uint8Array;
  guestPath: string;
  artifacts: Record<string, string>;
};

/** The memory-group budget for a run, in 64 KiB pages: the
 * protocol's ceiling (MEMORY_GROUP_MAXIMUM_PAGES, 1 GiB), which is also
 * the dEQP executables' own declared memory maximum, so the group can back
 * everything an executable may grow to. */
export const CTS_KGPU_GROUP_PAGES = 16384;

const sha = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

/** Upstream arguments. `--deqp-visibility=hidden` is required: a
 * gbm_surface is never on a screen, so the default `windowed` visibility
 * would make every window case NotSupported
 * (packages/registry/graphics-cts/src/tcuKandeloSurfacelessPlatform.cpp).
 * The case list is one path per line, which dEQP accepts for
 * --deqp-caselist-file. */
export function ctsArguments(suite: CtsSuite, surface: CtsKgpuSurface = ctsKgpuSurface()): string[] {
  return ctsLaunchArguments(suite, surface, [`--deqp-caselist-file=${CTS_CASELIST_PATH}`, "--deqp-archive-dir=/cts",
    `--deqp-log-filename=${CTS_QPA_PATH}`]);
}

/** Upstream arguments that make the executable write the cases it
 * registers to `ctsCaselistExportPath(suite)` instead of running them.
 * Package init still creates the suite's render context, so the surface
 * arguments are the ones a run uses: a context the platform cannot create
 * makes upstream skip the package and write an empty list, which the
 * inventory step refuses. */
export function ctsCaselistArguments(suite: CtsSuite, surface: CtsKgpuSurface = ctsKgpuSurface(),
    subtree?: string): string[] {
  // A subtree lists only the groups under it; upstream initializes no
  // group outside the filter.
  const filter = subtree ? [`--deqp-case=${CTS_SUITES[suite].root}.${subtree}*`] : [];
  return ctsLaunchArguments(suite, surface, ["--deqp-runmode=txt-caselist", "--deqp-archive-dir=/cts",
    `--deqp-log-filename=${CTS_QPA_PATH}`, "--deqp-caselist-export-file=/tmp/${packageName}-cases.${typeExtension}",
    ...filter]);
}

function ctsLaunchArguments(suite: CtsSuite, surface: CtsKgpuSurface, common: string[]): string[] {
  const argv0 = CTS_SUITES[suite].guestPath.slice(CTS_SUITES[suite].guestPath.lastIndexOf("/") + 1);
  // graphics-cts's GBM display and window factories
  // (tcuKandeloSurfacelessPlatform.cpp), which the runner backs with a kgpu
  // display computer, as every computer is. A gbm_surface is never on a
  // screen, so the windows are hidden.
  const gbm = ["--deqp-egl-display-type=gbm", "--deqp-egl-window-type=gbm", "--deqp-visibility=hidden"];
  if (suite === "egl") return [argv0, ...common, ...gbm];
  if (surface === "pbuffer") {
    // The slice 5 arguments: the platform's default, surfaceless display,
    // which has pbuffers only, so every render context is a 512x512
    // pbuffer (upstream's offscreen default) of the driver's RGBA8888,
    // depth 24, stencil 8 config.
    return [argv0, ...common, "--deqp-surface-type=pbuffer", "--deqp-gl-config-name=rgba8888d24s8ms0"];
  }
  // Hidden GBM windows (slice 6 Open decision 4), so every rendering
  // case draws into the default framebuffer of a window, which the driver
  // renders y-flipped into kgpu BOs (slice 5 ruling G9). The config is the
  // GBM display's RGBA8888, depth 24, stencil 8 one (EGL config ID 3,
  // native visual DRM_FORMAT_ARGB8888). The size is the slice 5 pbuffers',
  // so a difference from that record comes from the surface, not from a
  // smaller render target (the platform's default window is 256x256).
  return [argv0, ...common, ...gbm, "--deqp-surface-type=window", "--deqp-gl-config-name=rgba8888d24s8ms0",
    "--deqp-surface-width=512", "--deqp-surface-height=512"];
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

export async function buildCtsGuest(suite: CtsSuite): Promise<CtsGuest> {
  const spec = CTS_SUITES[suite];
  const program = readFileSync(resolveBinary(spec.program));
  const kernel = readFileSync(resolveBinary("kernel.wasm"));
  const gpuExecutor = readFileSync(resolveBinary("kandelo_gpu_executor32.wasm"));
  const image = KandeloImageFs.create();
  image.setImageCapacity(16 * 1024 * 1024);
  for (const path of ["/bin", "/tmp", "/cts"]) ensureDirRecursive(image, path);
  // The ordinary executable at its guest path, which the runner launches.
  writeVfsBinary(image, spec.guestPath, program, 0o755);
  // The package's grouped output (slice 6 ruling H8) where the shell
  // composer installs one (sharedMemoryProgramPath, addressed by the
  // ordinary executable's digest), so a memory-group launch of the
  // ordinary path runs it, as in any shipped image. Nothing is converted
  // here.
  const archive = readFileSync(resolveBinary(spec.grouped));
  const grouped = groupedOutput(archive);
  const variant = sharedMemoryProgramPath(sha(program));
  ensureDirRecursive(image, variant.slice(0, variant.lastIndexOf("/")));
  writeVfsBinary(image, variant, grouped, 0o755);
  const artifacts: Record<string, string> = { program: sha(program), kernel: sha(kernel),
    groupedProgram: sha(grouped), groupedArchive: sha(archive), gpuExecutor: sha(gpuExecutor) };
  if (spec.dataRoot) {
    // The data archive holds each GLES module's tree under its own root
    // (gles2/, gles3/); dEQP reads its suite's through the normal VFS under
    // --deqp-archive-dir. Only that tree is installed, so the image holds
    // what the suite reads.
    const data = readFileSync(resolveBinary(CTS_DATA));
    artifacts.data = sha(data);
    const entries = parseZipCentralDirectory(data);
    if (entries.length >= 5000 || entries.reduce((sum, entry) => sum + entry.uncompressedSize, 0) >= 8 * 1024 * 1024) {
      throw new Error("CTS data archive exceeds its bounds");
    }
    const names = new Set<string>();
    for (const entry of entries) {
      const parts = entry.fileName.split("/");
      if (!CTS_DATA_ROOTS.includes(parts[0]!) || parts.some(part => part === ".." || part === ".")
          || entry.fileName.includes("\\") || entry.isSymlink || names.has(entry.fileName)) {
        throw new Error(`Invalid CTS data archive member: ${entry.fileName}`);
      }
      names.add(entry.fileName);
      if (parts[0] !== spec.dataRoot) continue;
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
  return { suite, image: bytes, kernel, gpuExecutor, guestPath: spec.guestPath, artifacts };
}
