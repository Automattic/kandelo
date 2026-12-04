/**
 * End-to-end test for dlopen/dlsym/dlclose.
 *
 * Builds a shared Wasm library and a main program that loads it via dlopen,
 * then runs the program through the kernel and verifies output.
 */
import { describe, it, expect, beforeAll } from "vitest";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import {
  makeHostScratchTempRoot,
  runCentralizedProgram,
} from "./centralized-test-helper";
import { tryResolveBinary } from "../src/binary-resolver";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(__dirname, "../..");
const SYSROOT = join(REPO_ROOT, "sysroot");
const SYSROOT64 = join(REPO_ROOT, "sysroot64");

const hasSysroot = existsSync(join(SYSROOT, "lib", "libc.a"));
const hasSysroot64 = existsSync(join(SYSROOT64, "lib", "libc.a"));
// The resolver runCentralizedProgram boots from; legacy-path checks skipped
// this suite in source-only checkouts (kernel under local-binaries/source-only-v1).
const hasKernel = tryResolveBinary("kernel.wasm") !== null;
function hasCompiler(compiler = "wasm32posix-cc"): boolean {
  try {
    execFileSync(compiler, ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

const BUILD_DIR = makeHostScratchTempRoot("wasm-dlopen-e2e-");
const LIBRARY_PATH = "/usr/lib/test.so";

/** Build a shared Wasm library (.so side module) from C source. */
function buildSharedLib(
  source: string,
  name: string,
  compiler = "wasm32posix-cc",
): string {
  const srcPath = join(BUILD_DIR, `${name}.c`);
  const soPath = join(BUILD_DIR, `${name}.so`);
  writeFileSync(srcPath, source);
  execFileSync(compiler,
    ["-shared", "-fPIC", "-O2", srcPath, "-o", soPath],
    { stdio: "pipe" });
  execFileSync(join(REPO_ROOT, "scripts/run-wasm-fork-instrument.sh"),
    ["--entry", "env.fork", soPath, "-o", soPath], { cwd: REPO_ROOT, stdio: "pipe" });
  return soPath;
}

/** Build a main program with dlopen support. */
function buildMainProgram(
  source: string,
  name: string,
  extraArgs: string[] = [],
  compiler = "wasm32posix-cc",
): string {
  const srcPath = join(BUILD_DIR, `${name}.c`);
  const wasmPath = join(BUILD_DIR, `${name}.wasm`);
  writeFileSync(srcPath, source);
  execFileSync(compiler,
    ["-O2", "-ldl", ...extraArgs, srcPath, "-o", wasmPath],
    { stdio: "pipe" });
  // The SDK links the dynamic runtime, which can import fork even when the
  // fixture itself only calls dlopen. Instrument each executable fixture.
  execFileSync(join(REPO_ROOT, "scripts/run-wasm-fork-instrument.sh"),
    [wasmPath, "-o", wasmPath], { cwd: REPO_ROOT, stdio: "pipe" });
  return wasmPath;
}

describe.skipIf(!hasSysroot || !hasKernel || !hasCompiler())("dlopen end-to-end", () => {
  beforeAll(() => {
    mkdirSync(BUILD_DIR, { recursive: true });
  });

  it("opens and resolves the main program symbol scope", { timeout: 30_000 }, async () => {
    const wasmPath = buildMainProgram(
      readFileSync(join(__dirname, "fixtures", "dlopen-main-scope.c"), "utf8"),
      "test-dlopen-main",
      ["-Wl,--export-dynamic"],
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-main"],
      timeout: 10_000,
      useDefaultRootfs: false,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toBe("self=42 default=8 data=35\n");
    expect(result.stderr).toBe("");
  });

  it("loads a shared library and calls its functions via dlopen/dlsym", { timeout: 30_000 }, async () => {
    // Build the shared library
    const soPath = buildSharedLib(
      `
      int add(int a, int b) { return a + b; }
      int multiply(int a, int b) { return a * b; }
      `,
      "libmath",
    );

    // Build the main program
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(int argc, char *argv[]) {
        const char *lib_path = argv[1];

        void *lib = dlopen(lib_path, RTLD_LAZY);
        if (!lib) {
          printf("dlopen failed: %s\\n", dlerror());
          return 1;
        }

        int (*add)(int, int) = (int (*)(int, int))dlsym(lib, "add");
        if (!add) {
          printf("dlsym(add) failed: %s\\n", dlerror());
          return 1;
        }

        int (*multiply)(int, int) = (int (*)(int, int))dlsym(lib, "multiply");
        if (!multiply) {
          printf("dlsym(multiply) failed: %s\\n", dlerror());
          return 1;
        }

        printf("add(3, 4) = %d\\n", add(3, 4));
        printf("multiply(5, 6) = %d\\n", multiply(5, 6));

        dlclose(lib);
        printf("done\\n");
        return 0;
      }
      `,
      "test-dlopen",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("add(3, 4) = 7");
    expect(result.stdout).toContain("multiply(5, 6) = 30");
    expect(result.stdout).toContain("done");
  });

  // A name without a slash is searched for, as musl's loader does:
  // LD_LIBRARY_PATH, then /lib:/usr/local/lib:/usr/lib. SDL opens
  // libudev.so.1 this way. Before the search, dlopen stat()ed the bare name
  // relative to the working directory and failed.
  it("finds a library named without a slash in the library search path", { timeout: 30_000 }, async () => {
    const usrLib = buildSharedLib(`int which(void) { return 1; }`, "libwhich-usr");
    const optLib = buildSharedLib(`int which(void) { return 2; }`, "libwhich-opt");
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>
      #include <string.h>

      static int which(const char *name) {
        void *lib = dlopen(name, RTLD_NOW);
        if (!lib) { printf("%s: %s\\n", name, dlerror()); return -1; }
        int (*fn)(void) = (int (*)(void))dlsym(lib, "which");
        int value = fn ? fn() : -2;
        dlclose(lib);
        return value;
      }

      int main(void) {
        printf("bare=%d\\n", which("libwhich.so.1"));
        printf("missing=%d\\n", which("libabsent.so.1"));
        return 0;
      }
      `,
      "test-dlopen-search",
    );
    const run = (env: string[]) => runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-search"],
      env,
      useDefaultRootfs: false,
      execPrograms: new Map([["/usr/lib/libwhich.so.1", usrLib], ["/opt/lib/libwhich.so.1", optLib]]),
      timeout: 10_000,
    });
    const plain = await run([]);
    expect(plain.exitCode, `stdout=${plain.stdout}\nstderr=${plain.stderr}`).toBe(0);
    expect(plain.stdout).toBe(
      "bare=1\nlibabsent.so.1: library not found in the library search path\nmissing=-1\n");
    // LD_LIBRARY_PATH comes first; an empty or missing element is skipped.
    const env = await run(["LD_LIBRARY_PATH=/nonexistent::/opt/lib"]);
    expect(env.exitCode, `stdout=${env.stdout}\nstderr=${env.stderr}`).toBe(0);
    expect(env.stdout).toContain("bare=2\n");
  });

  it.skipIf(!hasSysroot64 || !hasCompiler("wasm64posix-cc"))(
    "loads and resolves a memory64 shared library through dlopen/dlsym",
    { timeout: 30_000 },
    async () => {
      const soPath = buildSharedLib(
        `
        long add(long a, long b) { return a + b; }
        static long counter = 40;
        long increment(void) { return ++counter; }
        `,
        "libmath64",
        "wasm64posix-cc",
      );
      const wasmPath = buildMainProgram(
        `
        #include <dlfcn.h>
        #include <stdio.h>

        int main(int argc, char *argv[]) {
          void *lib = dlopen(argv[1], RTLD_LAZY);
          if (!lib) {
            printf("dlopen failed: %s\\n", dlerror());
            return 1;
          }
          long (*add)(long, long) = (long (*)(long, long))dlsym(lib, "add");
          long (*increment)(void) = (long (*)(void))dlsym(lib, "increment");
          if (!add || !increment) {
            printf("dlsym failed: %s\\n", dlerror());
            return 2;
          }
          printf("add=%ld counter=%ld\\n", add(20, 22), increment());
          return dlclose(lib);
        }
        `,
        "test-dlopen64",
        [],
        "wasm64posix-cc",
      );

      const result = await runCentralizedProgram({
        programPath: wasmPath,
        argv: ["test-dlopen64", LIBRARY_PATH],
        useDefaultRootfs: false,
        execPrograms: new Map([[LIBRARY_PATH, soPath]]),
        timeout: 10_000,
      });

      expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
      expect(result.stdout).toBe("add=42 counter=41\n");
      expect(result.stderr).toBe("");
    },
  );

  it("reports dlerror for missing library", async () => {
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(void) {
        void *lib = dlopen("/nonexistent/lib.so", RTLD_LAZY);
        if (!lib) {
          printf("expected error: %s\\n", dlerror());
          return 0;
        }
        return 1;
      }
      `,
      "test-dlopen-error",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-error"],
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("expected error:");
  });

  // Side modules still link with --allow-undefined (their symbols resolve
  // against the main program), so an unresolvable one is only discovered at
  // dlopen. It must fail there, naming the symbol, not load and trap on the
  // first call.
  it("fails dlopen with dlerror naming a symbol nothing defines", { timeout: 30_000 }, async () => {
    const soPath = buildSharedLib(
      `
      extern int kandelo_symbol_nothing_defines(int);
      int calls_missing(int x) { return kandelo_symbol_nothing_defines(x) + 1; }
      `,
      "libunresolved",
    );
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_NOW);
        if (lib) {
          printf("unexpectedly loaded\\n");
          return 1;
        }
        const char *err = dlerror();
        printf("dlerror: %s\\n", err ? err : "(null)");
        return 0;
      }
      `,
      "test-dlopen-unresolved",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-unresolved", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toMatch(/^dlerror: .*kandelo_symbol_nothing_defines/m);
  });

  it("dlsym returns null for non-existent symbol", { timeout: 30_000 }, async () => {
    const soPath = buildSharedLib(
      `int foo(void) { return 42; }`,
      "libfoo",
    );

    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(int argc, char *argv[]) {
        void *lib = dlopen(argv[1], RTLD_LAZY);
        if (!lib) {
          printf("dlopen failed: %s\\n", dlerror());
          return 1;
        }

        void *sym = dlsym(lib, "nonexistent");
        if (!sym) {
          printf("expected: symbol not found\\n");
        } else {
          printf("unexpected: found symbol\\n");
        }

        dlclose(lib);
        return 0;
      }
      `,
      "test-dlsym-missing",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlsym-missing", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("expected: symbol not found");
  });
});
