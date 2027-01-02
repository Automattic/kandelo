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
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { resolvePackagePrefix } from "./package-prefix";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(__dirname, "../..");
const SYSROOT = join(REPO_ROOT, "sysroot");
const SYSROOT64 = join(REPO_ROOT, "sysroot64");

const hasSysroot = existsSync(join(SYSROOT, "lib", "libc.a"));
const hasSysroot64 = existsSync(join(SYSROOT64, "lib", "libc.a"));
// The resolver runCentralizedProgram boots from; legacy-path checks skipped
// this suite in source-only checkouts (kernel under local-binaries/source-only-v1).
const hasKernel = tryResolveBinary("kernel.wasm") !== null;
function hasCompiler(compiler = "wasm32-kandelo-cc"): boolean {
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
  compiler = "wasm32-kandelo-cc",
  extraArgs: string[] = [],
): string {
  const srcPath = join(BUILD_DIR, `${name}.c`);
  const soPath = join(BUILD_DIR, `${name}.so`);
  writeFileSync(srcPath, source);
  execFileSync(compiler,
    ["-shared", "-fPIC", "-O2", ...extraArgs, srcPath, "-o", soPath],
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
  compiler = "wasm32-kandelo-cc",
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

  it("loads a library whose env imports only its program provides", { timeout: 30_000 }, async () => {
    // A program that imports what no host provides is refused before it
    // starts. That rule must not ask the same of what the program loads.
    const soPath = buildSharedLib(
      "int from_program(int); int call_program(int value) { return from_program(value) + 1; }", "libasks");
    expect(WebAssembly.Module.imports(new WebAssembly.Module(new Uint8Array(readFileSync(soPath)))))
      .toContainEqual({ module: "env", name: "from_program", kind: "function" });
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>
      __attribute__((used, visibility("default"))) int from_program(int value) { return value * 2; }
      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_NOW);
        if (!lib) { puts(dlerror()); return 1; }
        int (*call)(int) = (int (*)(int))dlsym(lib, "call_program");
        if (!call) return 2;
        printf("answer=%d\\n", call(20));
        return 0;
      }
      `,
      "test-dlopen-asks-program", ["-Wl,--export-dynamic"]);
    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-asks-program", "/libasks.so"],
      execPrograms: new Map([["/libasks.so", soPath]]),
      timeout: 10_000,
      useDefaultRootfs: false,
    });
    expect(result.stdout, result.stderr).toBe("answer=41\n");
    expect(result.exitCode).toBe(0);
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
  // libudev.so.1 this way. Before the search, dlopen opened the bare name
  // relative to the working directory.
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
      "bare=1\nlibabsent.so.1: library not found in the library search path: libabsent.so.1\nmissing=-1\n");
    // LD_LIBRARY_PATH comes first; an empty or missing element is skipped.
    const env = await run(["LD_LIBRARY_PATH=/nonexistent::/opt/lib"]);
    expect(env.exitCode, `stdout=${env.stdout}\nstderr=${env.stderr}`).toBe(0);
    expect(env.stdout).toContain("bare=2\n");
    // So is an element whose component exceeds NAME_MAX: open fails with
    // ENAMETOOLONG, which musl's path_open skips like ENOENT.
    const long = await run([`LD_LIBRARY_PATH=/${"x".repeat(300)}:/opt/lib`]);
    expect(long.exitCode, `stdout=${long.stdout}\nstderr=${long.stderr}`).toBe(0);
    expect(long.stdout).toContain("bare=2\n");
  });

  // The libudev that SDL opens: libudev-zero's side module, installed as
  // /usr/lib/libudev.so.1 (its [[side_modules]] entry), loaded by soname in
  // an ordinary process, enumerating the kernel's input devices from sysfs
  // as SDL's udev input does (SDL_udev.c, SDL_UDEV_Scan).
  // A side module resolves its libc imports against the program's exports:
  // libc is linked into the program, not shared, so a program that opens
  // libudev must export every function libudev imports from env (read from
  // the module, not listed here). Without the exports the load fails with
  // "unresolved side module binding: calloc".
  const programExportsFor = (sideModule: string) => WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(sideModule)))
    .filter(entry => entry.module === "env" && entry.kind === "function" && !entry.name.startsWith("__kandelo_fork_"))
    .map(entry => entry.name);
  it("libudev-zero's side module lists the kernel's input devices when opened by soname", { timeout: 300_000 }, async () => {
    const udev = join(resolvePackagePrefix("libudev-zero"), "lib/libudev.so");
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      typedef void *(*new_fn)(void);
      typedef void *(*enumerate_new_fn)(void *);
      typedef int (*match_fn)(void *, const char *);
      typedef int (*scan_fn)(void *);
      typedef void *(*entry_fn)(void *);
      typedef const char *(*name_fn)(void *);
      typedef void *(*device_fn)(void *, const char *);
      typedef const char *(*property_fn)(void *, const char *);

      int main(void) {
        void *lib = dlopen("libudev.so.1", RTLD_NOW);
        if (!lib) { printf("dlopen: %s\\n", dlerror()); return 1; }
        new_fn udev_new = (new_fn)dlsym(lib, "udev_new");
        enumerate_new_fn enumerate_new = (enumerate_new_fn)dlsym(lib, "udev_enumerate_new");
        match_fn match = (match_fn)dlsym(lib, "udev_enumerate_add_match_subsystem");
        scan_fn scan = (scan_fn)dlsym(lib, "udev_enumerate_scan_devices");
        entry_fn first = (entry_fn)dlsym(lib, "udev_enumerate_get_list_entry");
        entry_fn next = (entry_fn)dlsym(lib, "udev_list_entry_get_next");
        name_fn entry_name = (name_fn)dlsym(lib, "udev_list_entry_get_name");
        device_fn from_syspath = (device_fn)dlsym(lib, "udev_device_new_from_syspath");
        name_fn devnode = (name_fn)dlsym(lib, "udev_device_get_devnode");
        property_fn property = (property_fn)dlsym(lib, "udev_device_get_property_value");
        if (!udev_new || !enumerate_new || !match || !scan || !first || !next || !entry_name
            || !from_syspath || !devnode || !property) { printf("dlsym: %s\\n", dlerror()); return 2; }
        void *udev = udev_new();
        void *enumerate = enumerate_new(udev);
        match(enumerate, "input");
        scan(enumerate);
        for (void *entry = first(enumerate); entry; entry = next(entry)) {
          void *device = from_syspath(udev, entry_name(entry));
          const char *node = device ? devnode(device) : NULL;
          if (!node) continue;
          const char *keyboard = property(device, "ID_INPUT_KEYBOARD");
          const char *mouse = property(device, "ID_INPUT_MOUSE");
          printf("%s keyboard=%s mouse=%s\\n", node, keyboard ? keyboard : "-", mouse ? mouse : "-");
        }
        return 0;
      }
      `,
      "test-libudev-soname",
      programExportsFor(udev).map(name => `-Wl,--export=${name}`),
    );
    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-libudev-soname"],
      useDefaultRootfs: false,
      execPrograms: new Map([["/usr/lib/libudev.so.1", udev]]),
      timeout: 30_000,
    });
    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout, result.stderr).toMatch(/^\/dev\/input\/event0 keyboard=1 /m);
    expect(result.stdout, result.stderr).toMatch(/^\/dev\/input\/event1 .*mouse=1$/m);
  });

  it.skipIf(!hasSysroot64 || !hasCompiler("wasm64-kandelo-cc"))(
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
        "wasm64-kandelo-cc",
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
        "wasm64-kandelo-cc",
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

  it("binds a side module's own function and data through GOT imports", { timeout: 30_000 }, async () => {
    const soPath = buildSharedLib(
      `
      int got_local_value = 6;
      int got_local_function(int input) { return input + 1; }
      int call_own_got(int input) {
        int (*volatile function)(int) = got_local_function;
        int *volatile data = &got_local_value;
        return function(input) + *data;
      }
      `,
      "libselfgot",
      "wasm32-kandelo-cc",
      ["-fvisibility=default", "-Wl,--no-export-dynamic", "-Wl,--export=call_own_got"],
    );
    const sideModule = new WebAssembly.Module(new Uint8Array(readFileSync(soPath)));
    expect(WebAssembly.Module.imports(sideModule)).toEqual(expect.arrayContaining([
      { module: "GOT.func", name: "got_local_function", kind: "global" },
      { module: "GOT.mem", name: "got_local_value", kind: "global" },
    ]));

    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_LOCAL | RTLD_NOW);
        if (!lib) {
          fprintf(stderr, "%s\\n", dlerror());
          return 1;
        }
        int (*call)(int) = (int (*)(int))dlsym(lib, "call_own_got");
        if (!call) return 2;
        printf("got=%d\\n", call(35));
        return dlclose(lib);
      }
      `,
      "test-dlopen-self-got",
    );
    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-self-got", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });
    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toBe("got=42\n");
    expect(result.stderr).toBe("");
  });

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

  // A refusal the engine reports (here, instantiation finds no import
  // object for a module the side module names) does not mention the
  // library; dlerror must still say which library failed to load.
  it("names the library in dlerror when the host's refusal does not", { timeout: 30_000 }, async () => {
    const soPath = buildSharedLib(
      `
      __attribute__((import_module("kandelo_no_such_module"), import_name("absent")))
      int absent(void);
      int calls_absent(void) { return absent(); }
      `,
      "libforeignimport",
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
      "test-dlopen-foreign-import",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-foreign-import", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toMatch(/^dlerror: .*kandelo_no_such_module.*: \/usr\/lib\/test\.so$/m);
  });

  // The engine refuses the module before the linker sees it. Its error is
  // the only account of the cause.
  it("gives the engine's reason in dlerror for a library it can't compile", { timeout: 30_000 }, async () => {
    const soPath = buildSharedLib(`int add(int a, int b) { return a + b; }`, "libbroken");
    const library = readFileSync(soPath);
    // local.get, local.get, i32.add, end: make the sum an i64.add.
    const sum = library.findIndex((byte, at) => byte === 0x6a && library[at + 1] === 0x0b && library[at - 2] === 0x20);
    expect(sum).toBeGreaterThan(0);
    library[sum] = 0x7c;
    writeFileSync(soPath, library);
    const wasmPath = buildMainProgram(
      `
      #include <dlfcn.h>
      #include <stdio.h>

      int main(int argc, char **argv) {
        if (dlopen(argv[1], RTLD_NOW)) return 1;
        printf("dlerror: %s\\n", dlerror());
        return 0;
      }
      `,
      "test-dlopen-broken",
    );

    const result = await runCentralizedProgram({
      programPath: wasmPath,
      argv: ["test-dlopen-broken", LIBRARY_PATH],
      useDefaultRootfs: false,
      execPrograms: new Map([[LIBRARY_PATH, soPath]]),
      timeout: 10_000,
    });

    expect(result.exitCode, `stdout=${result.stdout}\nstderr=${result.stderr}`).toBe(0);
    expect(result.stdout).toMatch(/^dlerror: .*i64\.add.*: \/usr\/lib\/test\.so$/m);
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
