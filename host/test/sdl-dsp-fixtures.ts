import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { tryResolveBinarySet } from "../src/shared/binary-resolver";

const testDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(testDir, "../..");
const resolveBinaryScript = join(repoRoot, "scripts/resolve-binary.sh");

const SDL_DSP_FIXTURES = [
  "programs/sdl-dsp-test/sdl2-dsp-test.wasm",
  "programs/sdl-dsp-test/sdl3-dsp-test.wasm",
] as const;
const PLAYWAVE_FIXTURES = ["programs/playwave.wasm"] as const;

const SDL_DSP_PACKAGES = [
  "sdl-dsp-test",
  "sdl2-mixer-playwave",
] as const;

function binaryResolves(relativePath: string): boolean {
  try {
    execFileSync("bash", [resolveBinaryScript, relativePath], {
      cwd: repoRoot,
      stdio: "ignore",
    });
    return true;
  } catch {
    return false;
  }
}

/**
 * Materialize the upstream-SDL integration fixtures through the normal
 * package resolver. Audio suites call it in their SDL-specific setup.
 */
export function ensureSdlDspFixtures(): void {
  // The resolver can authenticate the already installed package closures.
  // Resolve them by owner so SDL2 and SDL3 cannot come from different builds.
  if (tryResolveBinarySet(SDL_DSP_FIXTURES) && tryResolveBinarySet(PLAYWAVE_FIXTURES)) {
    return;
  }

  const rustcVersion = execFileSync("rustc", ["-vV"], {
    cwd: repoRoot,
    encoding: "utf8",
  });
  const hostTarget = /^host:\s*(\S+)$/m.exec(rustcVersion)?.[1];
  if (!hostTarget) {
    throw new Error(
      "[audio-integration] rustc -vV did not report a host target",
    );
  }

  // A checkout without the closures needs the normal package resolver. It
  // owns dependency and source/cache invalidation, and simply finding a file
  // under a legacy output path could run stale SDL
  // fixtures after package metadata, patches, or the cache key changes.
  console.log("[audio-integration] Resolving SDL2/SDL3 /dev/dsp fixtures...");
  for (const packageName of SDL_DSP_PACKAGES) {
    execFileSync(
      "cargo",
      [
        "run",
        "-p",
        "xtask",
        "--target",
        hostTarget,
        "--quiet",
        "--",
        "build-deps",
        "resolve",
        packageName,
        "--arch",
        "wasm32",
        "--binaries-dir",
        join(repoRoot, "binaries"),
      ],
      { cwd: repoRoot, stdio: "inherit" },
    );
  }

  for (const fixture of [...SDL_DSP_FIXTURES, ...PLAYWAVE_FIXTURES]) {
    if (!binaryResolves(fixture)) {
      throw new Error(
        `[audio-integration] package resolver did not materialize ${fixture}`,
      );
    }
  }
}
