import { beforeAll, describe, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { tryResolveBinary } from "../src/binary-resolver";
import {
  FORK_CAP_DYLINK_MAIN,
  FORK_CAP_SIDE_ENTRY,
  readForkInstrumentCapabilities,
} from "../src/dylink";
import { readLibrary } from "./support/wasm-reader";
import {
  makeHostScratchTempRoot,
  runCentralizedProgram,
} from "./centralized-test-helper";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { buildVforkSideModuleFixture } from "./vfork-side-module-fixture";
import { stampFixtureAbiContract } from "./support/compile-sdk-fixture";

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, "../..");
const sysroot = join(repoRoot, "sysroot");
const glueDir = join(repoRoot, "libc", "glue");
// Use the SDK's link contracts for the main program and side modules,
// including its shadow stack size.
//
// Absolute path, never a bare `wasm32posix-cc`: a bare name resolves through
// PATH and can pick up a different worktree's SDK.
const cc = join(repoRoot, "sdk", "bin", "wasm32posix-cc");
const instrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
// Stage the built `.so` under `<repoRoot>/target` (never an in-kernel tmpfs
// scratch prefix) so the guest reaches the real host file through
// NodePlatformIO. `os.tmpdir()` can resolve under `/tmp` (the nix dev shell on
// Linux sets `TMPDIR=/tmp/nix-shell.*`), where the in-kernel tmpfs would serve
// the path instead and the guest dlopen would fail with "cannot stat library".
const buildDir = makeHostScratchTempRoot("kandelo-fork-from-side-module-");
const hasPrerequisites =
  existsSync(join(sysroot, "lib", "libc.a"))
  && (
    // The resolver runCentralizedProgram boots from; legacy-path checks
    // skipped this suite in source-only checkouts.
    tryResolveBinary("kernel.wasm") !== null
  );

if (process.env.KANDELO_REQUIRE_SIDE_MODULE_FORK_E2E === "1" && !hasPrerequisites) {
  throw new Error(
    "side-module fork e2e was required but sysroot/libc.a or kernel.wasm is missing",
  );
}

function instrumentInPlace(wasmPath: string, entry?: string): void {
  const output = `${wasmPath}.instrumented`;
  const args = [wasmPath, "-o", output];
  if (entry) {
    args.push("--entry", entry);
  } else {
    // These executables deliberately load arbitrary fork-returning plugins.
    // The default traced-entries contract correctly refuses such imports.
    args.push("--side-modules", "assume-all-entries-fork-returning");
  }
  execFileSync(instrument, args, { stdio: "pipe" });
  renameSync(output, wasmPath);
  stampFixtureAbiContract(wasmPath);
}

/**
 * Build a side module.
 *
 * `-shared -fPIC` selects the SDK's side-module link (shared_link_flags():
 * -nostdlib, --experimental-pic, --shared, --shared-memory, --export-all,
 * --allow-undefined), straight from the .c with no intermediate object.
 *
 * `--Bdynamic` and its dependency list are caller inputs: for a shared link
 * build_clang_args_internal() in crates/kandelo-cc/src/driver.rs leaves
 * `defer_executable_inputs` false, so it pushes the caller's arguments verbatim
 * and appends shared_link_flags() after them. That
 * ordering is what puts a `needed_dynlibs` entry in the consumer's dylink.0
 * section for the DT_NEEDED closure test below.
 *
 * The dependencies are passed as plain positional arguments rather than
 * folded into the `-Wl,` list. clang splits a `-Wl,` operand on COMMAS, so
 * `-Wl,--Bdynamic,<path>` would corrupt any path containing one; a bare path
 * with a known-unknown extension is forwarded to the linker untouched and in
 * position.
 */
function buildSharedLibrary(
  source: string,
  name = "libforkinside",
  dependencies: readonly string[] = [],
): string {
  const sourcePath = join(buildDir, `${name}.c`);
  const libraryPath = join(buildDir, `${name}.so`);
  writeFileSync(sourcePath, `${source}
    #include "abi_constants.h"
    __attribute__((export_name("__abi_version")))
    unsigned __abi_version(void) { return WASM_POSIX_ABI_VERSION; }
  `);
  execFileSync(cc, [
    "-shared",
    "-fPIC",
    "-O2",
    `-I${glueDir}`,
    sourcePath,
    ...(dependencies.length === 0 ? [] : ["-Wl,--Bdynamic", ...dependencies]),
    "-o",
    libraryPath,
  ], { stdio: "pipe" });
  instrumentInPlace(libraryPath, "env.fork");
  return libraryPath;
}

function linkMainProgram(source: string, exportFlag: string, linkFlags: string[] = []): string {
  const sourcePath = join(buildDir, "fork-from-side-main.c");
  const wasmPath = join(buildDir, "fork-from-side-main.wasm");
  writeFileSync(sourcePath, source);
  // The driver supplies the target, the sysroot, -nostdlib, the codegen
  // flags, the syscall glue, compiler_rt.c, cxxrt.c, crt1.o, and libc.a.
  // With `-rdynamic`, `-ldl` retains the fork entry for the plugin.
  execFileSync(cc, [
    "-O2",
    "-ldl",
    sourcePath,
    exportFlag,
    ...linkFlags,
    "-o",
    wasmPath,
  ], { stdio: "pipe" });
  return wasmPath;
}

function buildMainProgram(source: string, exportFlag = "-Wl,--export-all"): string {
  const wasmPath = linkMainProgram(source, exportFlag);
  instrumentInPlace(wasmPath);
  return wasmPath;
}

function encodeLegacyLoaderImports(wasmPath: string): void {
  // The SDK refuses to link retired loader imports. Introduce them into the
  // linked fixture so it presents the original ABI to the fork instrumenter.
  const watPath = `${wasmPath}.wat`;
  const features = [
    "--enable-threads", "--enable-exceptions", "--enable-tail-call", "--enable-annotations",
  ];
  execFileSync("wasm2wat", [...features, wasmPath, "-o", watPath], { stdio: "pipe" });
  let wat = readFileSync(watPath, "utf8");
  for (const name of ["dlopen", "dlsym"]) {
    const placeholder = `(import "env" "__fixture_${name}" `;
    expect(wat.split(placeholder)).toHaveLength(2);
    wat = wat.replace(placeholder, `(import "env" "__wasm_${name}" `);
  }
  writeFileSync(watPath, wat);
  execFileSync("wat2wasm", [...features, watPath, "-o", wasmPath], { stdio: "pipe" });
}

describe.skipIf(!hasPrerequisites)("fork from a dlopened side module", () => {
  beforeAll(() => mkdirSync(buildDir, { recursive: true }));

  it("preserves the side frame in both processes when -ldl supplies the fork entry", async () => {
    const libraryPath = buildSharedLibrary(`
      extern int fork(void);
      extern void exit(int);
      int side_fork(void) {
        volatile int preserved = 37;
        int pid = fork();
        if (preserved != 37) exit(91);
        if (pid == 0) exit(0);
        return pid;
      }
    `);
    const programPath = buildMainProgram(`
      #include <dlfcn.h>
      #include <stdlib.h>
      #include <stdio.h>
      #include <sys/wait.h>
      #include <unistd.h>
      typedef int (*side_fork_fn)(void);
      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_NOW);
        if (!lib) {
          fprintf(stderr, "dlopen failed: %s\\n", dlerror());
          return 2;
        }
        side_fork_fn side_fork = (side_fork_fn)dlsym(lib, "side_fork");
        if (!side_fork) return 3;
        for (int i = 0; i < 2; i++) {
          int pid = side_fork();
          if (pid < 0) return 4;
          if (pid == 0) {
            if (dlclose(lib) != 0) exit(7);
            exit(0);
          }
          int status = 0;
          if (waitpid(pid, &status, 0) != pid) return 5;
          if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) return 6;
        }
        if (dlclose(lib) != 0) return 8;
        puts("side fork ok");
        return 0;
      }
    `, "-rdynamic");

    // Ensure the compiler actually produced a side module with fork state;
    // a stale/inert fixture must never turn this into a false-positive run.
    const libraryModule = new WebAssembly.Module(
      new Uint8Array(readFileSync(libraryPath)) as unknown as BufferSource,
    );
    expect(WebAssembly.Module.exports(libraryModule).map((entry) => entry.name))
      .toContain("wpk_fork_state");
    expect(readForkInstrumentCapabilities(libraryModule) & FORK_CAP_SIDE_ENTRY)
      .toBe(FORK_CAP_SIDE_ENTRY);
    const programModule = new WebAssembly.Module(
      new Uint8Array(readFileSync(programPath)) as unknown as BufferSource,
    );
    expect(readForkInstrumentCapabilities(programModule) & FORK_CAP_DYLINK_MAIN)
      .toBe(FORK_CAP_DYLINK_MAIN);

    const pluginPath = "/lib/libforkinside.so";
    const result = await runCentralizedProgram({
      programPath,
      argv: ["fork-from-side-main", pluginPath],
      execPrograms: new Map([[pluginPath, libraryPath]]),
      useDefaultRootfs: false,
      timeout: 30_000,
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("side fork ok");
    expect(result.hostDiagnostics).toEqual([]);
  }, 30_000);

  it("runs mode-1 vfork from a real side-module frame in the production worker path", async () => {
    const fixture = buildVforkSideModuleFixture();
    try {
      stampFixtureAbiContract(fixture.libraryPath);
      stampFixtureAbiContract(fixture.programPath);
      const libraryBytes = new Uint8Array(readFileSync(fixture.libraryPath));
      const imageOwner = KandeloImageFs.create();
      imageOwner.mkdir("/lib", 0o755);
      imageOwner.createFileWithOwner(
        "/lib/libvforkinside.so",
        0o755,
        0,
        0,
        libraryBytes,
      );

      const result = await runCentralizedProgram({
        programPath: fixture.programPath,
        argv: ["vfork-from-side-main", "/lib/libvforkinside.so"],
        timeout: 30_000,
        rootfsImage: await imageOwner.saveImage(),
      });
      expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
      expect(result.stderr).toBe("");
      expect(result.stdout.match(/PRODUCTION_SIDE_VFORK_ROUND_TRIP/g))
        .toHaveLength(2);
      expect(result.stdout).toContain("PRODUCTION_SIDE_VFORK_PASS");
    } finally {
      fixture.cleanup();
    }
  }, 30_000);

  it("replays a fork issued while dlopen runs a side-module constructor", async () => {
    const libraryPath = buildSharedLibrary(`
      extern int fork(void);
      extern void exit(int);
      static int constructor_child = -1;
      __attribute__((constructor))
      static void fork_during_constructor(void) {
        volatile int preserved = 73;
        int pid = fork();
        if (preserved != 73) exit(92);
        if (pid == 0) exit(0);
        constructor_child = pid;
      }
      int constructor_child_pid(void) {
        return constructor_child;
      }
    `);
    const programPath = buildMainProgram(`
      #include <dlfcn.h>
      #include <stdio.h>
      #include <sys/wait.h>
      typedef int (*constructor_child_pid_fn)(void);
      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_NOW);
        if (!lib) {
          fprintf(stderr, "constructor dlopen failed: %s\\n", dlerror());
          return 2;
        }
        constructor_child_pid_fn child_pid =
          (constructor_child_pid_fn)dlsym(lib, "constructor_child_pid");
        if (!child_pid) return 3;
        int pid = child_pid();
        if (pid <= 0) return 4;
        int status = 0;
        if (waitpid(pid, &status, 0) != pid) return 5;
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) return 6;
        puts("constructor fork ok");
        return 0;
      }
    `);

    const result = await runCentralizedProgram({
      programPath,
      argv: ["fork-from-constructor-main", libraryPath],
      timeout: 30_000,
      io: new NodePlatformIO(),
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("constructor fork ok");
  }, 30_000);

  it("lowers the original two-argument loader before a constructor can fork", async () => {
    const libraryPath = buildSharedLibrary(`
      extern int fork(void);
      extern void exit(int);
      static int constructor_child = -1;
      __attribute__((constructor))
      static void fork_during_legacy_load(void) {
        volatile int preserved = 89;
        int pid = fork();
        if (preserved != 89) exit(93);
        if (pid == 0) exit(0);
        constructor_child = pid;
      }
      int legacy_constructor_child_pid(void) {
        return constructor_child;
      }
    `, "liblegacy-constructor-fork");
    const programPath = linkMainProgram(`
      #include <fcntl.h>
      #include <stdio.h>
      #include <stdlib.h>
      #include <string.h>
      #include <sys/stat.h>
      #include <sys/wait.h>
      #include <unistd.h>

      __attribute__((import_module("env"), import_name("__fixture_dlopen")))
      extern int legacy_host_dlopen(const void *, int);
      __attribute__((import_module("env"), import_name("__fixture_dlsym")))
      extern int legacy_host_dlsym(int, const char *, int);

      static int legacy_open(const char *path) {
        struct stat st;
        if (stat(path, &st) != 0 || st.st_size <= 0) return 0;
        int fd = open(path, O_RDONLY);
        if (fd < 0) return 0;
        void *bytes = malloc((size_t)st.st_size);
        if (!bytes) {
          close(fd);
          return 0;
        }
        ssize_t total = 0;
        while (total < st.st_size) {
          ssize_t count = read(
            fd, (char *)bytes + total, (size_t)(st.st_size - total));
          if (count <= 0) break;
          total += count;
        }
        close(fd);
        int handle = total == st.st_size
          ? legacy_host_dlopen(bytes, (int)st.st_size)
          : 0;
        free(bytes);
        return handle;
      }

      typedef int (*child_pid_fn)(void);
      int main(int argc, char **argv) {
        int handle = legacy_open(argv[1]);
        if (handle <= 0) {
          fputs("legacy loader failed\\n", stderr);
          return 2;
        }
        const char *symbol = "legacy_constructor_child_pid";
        child_pid_fn child_pid = (child_pid_fn)(long)legacy_host_dlsym(
          handle, symbol, (int)strlen(symbol));
        if (!child_pid) return 3;
        int pid = child_pid();
        if (pid <= 0) return 4;
        int status = 0;
        if (waitpid(pid, &status, 0) != pid) return 5;
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) return 6;
        puts("lowered legacy constructor fork ok");
        return 0;
      }
    `, "-Wl,--export-all", ["-Wl,--undefined=fork"]);
    encodeLegacyLoaderImports(programPath);
    const linked = new WebAssembly.Module(readFileSync(programPath));
    expect(WebAssembly.Module.imports(linked)).toEqual(expect.arrayContaining([
      { module: "env", name: "__wasm_dlopen", kind: "function" },
      { module: "env", name: "__wasm_dlsym", kind: "function" },
    ]));
    instrumentInPlace(programPath);

    const programModule = new WebAssembly.Module(
      new Uint8Array(readFileSync(programPath)) as unknown as BufferSource,
    );
    const imports = WebAssembly.Module.imports(programModule);
    expect(imports.some(
      (entry) => entry.module === "env" && entry.name === "__wasm_dlopen",
    )).toBe(false);
    expect(imports.some(
      (entry) => entry.module === "env"
        && entry.name === "__wasm_dlopen_prepare",
    )).toBe(true);
    expect(WebAssembly.Module.exports(programModule).map((entry) => entry.name))
      .toContain("__wasm_posix_signal_checkpoint");

    const result = await runCentralizedProgram({
      programPath,
      argv: ["legacy-constructor-main", libraryPath],
      timeout: 30_000,
      io: new NodePlatformIO(),
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("lowered legacy constructor fork ok");
  }, 30_000);

  it("resolves and replays a real DT_NEEDED closure from the process VFS", async () => {
    const providerPath = buildSharedLibrary(`
      int dependency_value(void) {
        return 41;
      }
    `, "libneeded-provider");
    const consumerPath = buildSharedLibrary(`
      extern int dependency_value(void);
      int needed_value(void) {
        return dependency_value() + 1;
      }
    `, "libneeded-consumer", [providerPath]);
    const consumerBytes = new Uint8Array(readFileSync(consumerPath));
    expect(readLibrary(consumerBytes).metadata.neededDynlibs.some(
      (dependency) => dependency.endsWith("libneeded-provider.so"),
    )).toBe(true);

    const programPath = buildMainProgram(`
      #include <dlfcn.h>
      #include <stdlib.h>
      #include <stdio.h>
      #include <sys/wait.h>
      #include <unistd.h>
      typedef int (*needed_value_fn)(void);
      int main(int argc, char **argv) {
        void *lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        if (!lib) {
          fprintf(stderr, "needed dlopen failed: %s\\n", dlerror());
          return 2;
        }
        needed_value_fn needed_value =
          (needed_value_fn)dlsym(lib, "needed_value");
        if (!needed_value || needed_value() != 42) return 3;
        int pid = fork();
        if (pid < 0) return 4;
        if (pid == 0) {
          if (needed_value() != 42) exit(5);
          if (dlclose(lib) != 0) exit(6);
          exit(0);
        }
        int status = 0;
        if (waitpid(pid, &status, 0) != pid) return 7;
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) return 8;
        if (needed_value() != 42) return 9;
        if (dlclose(lib) != 0) return 10;
        puts("needed fork ok");
        return 0;
      }
    `);

    const result = await runCentralizedProgram({
      programPath,
      argv: ["fork-needed-main", consumerPath],
      timeout: 30_000,
      io: new NodePlatformIO(),
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("needed fork ok");
  }, 30_000);
});
