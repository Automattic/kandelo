/**
 * The shared GL driver fixture (host/test/fixtures/shared-gl) as the files of
 * a computer: a program and a library that both call EGL and GLES.
 * WHY TypeScript: it feeds the Node host's API and Playwright.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { sharedMemoryProgramPath } from "../../src/program/shared-memory-program";
import { resolvePackagePrefix } from "../package-prefix";

const root = fileURLToPath(new URL("../../..", import.meta.url));

/** `shared` has one driver file, `static` a driver in the program, `mixed` a
 * driver in the program beside a library that needs the file, and `plugin` a
 * program without GL that opens the library at run time. */
export type SharedGlVariant = "shared" | "static" | "mixed" | "plugin";
export const SHARED_GL_PROGRAM = "/usr/bin/shared-gl";

/** What one run of each variant prints. A renderer that rasterizes draws the
 * triangle green; over Node's double the red clear stays. */
export const sharedGlOutput = (variant: SharedGlVariant, rasterizes: boolean): string => variant === "plugin"
  ? "plugin passed\nplugin in a child passed\nplugin again passed\n"
  : `triangle ${rasterizes ? "0 255 0" : "255 0 0"} 255\n`
    + "child of the program passed\nchild of the library passed\nshared-gl passed\n";

export interface SharedGlFixture {
  directory: string;
  /** Guest path to host path, grouped variants included. */
  files(variant: SharedGlVariant): Record<string, string>;
}

/** Build into a new directory, which the caller removes. */
export function buildSharedGlFixture(): SharedGlFixture {
  mkdirSync(join(root, ".scratch"), { recursive: true });
  const directory = mkdtempSync(join(root, ".scratch/shared-gl-"));
  const driver = join(resolvePackagePrefix("kandelo-gl"), "lib");
  execFileSync("bash", [join(root, "host/test/fixtures/shared-gl/build.sh"), directory, driver],
    { cwd: root, stdio: "pipe" });
  return {
    directory,
    files(variant) {
      const files: Record<string, string> = {};
      const add = (path: string, file: string, grouped: string) => {
        const digest = createHash("sha256").update(readFileSync(file)).digest("hex");
        files[path] = file;
        files[sharedMemoryProgramPath(digest)] = grouped;
      };
      const program = join(directory, variant, "program");
      add(SHARED_GL_PROGRAM, program, `${program}.grouped`);
      if (variant !== "static") {
        const scene = join(directory, "shared/libscene.so.1");
        add("/usr/lib/libscene.so.1", scene, `${scene}.grouped`);
        add("/usr/lib/libkandelo-gl.so.1", join(driver, "libkandelo-gl.so"), join(driver, "libkandelo-gl-shared.wasm"));
      }
      for (const file of Object.values(files)) if (!existsSync(file)) throw new Error(`${file} was not built`);
      return files;
    },
  };
}
