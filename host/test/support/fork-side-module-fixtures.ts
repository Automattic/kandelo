/**
 * Side-module fork fixtures shared by host/node/test/fork-on-demand-side-module.test.ts
 * and the browser spec apps/browser-demos/test/fork-on-demand-resume.spec.ts:
 * a program that dlopens a library, each built and fork-instrumented in a
 * given resume mode.
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stampFixtureAbiContract } from "./compile-sdk-fixture";

const repoRoot = join(import.meta.dirname, "../../..");
const cc = join(repoRoot, "sdk", "bin", "wasm32posix-cc");
const instrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
const glueDir = join(repoRoot, "libc", "glue");

export const FORK_ON_DEMAND_ARGS = ["--resume", "on-demand", "--post-optimize", "none"] as const;
/** Where the programs expect the library, passed as their argv[1]. */
export const FORK_SIDE_LIBRARY_PATH = "/lib/libfork.so";

function instrumentInPlace(path: string, args: readonly string[]): void {
  execFileSync(instrument, [path, "-o", `${path}.instrumented`, ...args], { stdio: "pipe" });
  renameSync(`${path}.instrumented`, path);
  stampFixtureAbiContract(path);
}

export interface ForkSideFixture {
  readonly libraryPath: string;
  readonly programPath: string;
  cleanup(): void;
}

/**
 * Build `library` as a side module and `main` as a program that dlopens it,
 * instrumenting the program with `mode` and the library with `libraryMode`.
 */
export function buildForkSideFixture(
  library: string,
  main: string,
  mode: readonly string[],
  libraryMode: readonly string[] = mode,
  scratch: string = tmpdir(),
): ForkSideFixture {
  mkdirSync(scratch, { recursive: true });
  const dir = mkdtempSync(join(scratch, "kandelo-fork-side-"));
  try {
    const libraryPath = join(dir, "libfork.so");
    const programPath = join(dir, "program.wasm");
    writeFileSync(join(dir, "lib.c"), `${library}
      #include "abi_constants.h"
      __attribute__((export_name("__abi_version")))
      unsigned __abi_version(void) { return WASM_POSIX_ABI_VERSION; }
    `);
    writeFileSync(join(dir, "main.c"), main);
    execFileSync(cc, ["-shared", "-fPIC", "-O2", `-I${glueDir}`, join(dir, "lib.c"), "-o", libraryPath], {
      stdio: "pipe",
    });
    execFileSync(cc, ["-O2", "-ldl", join(dir, "main.c"), "-rdynamic", "-o", programPath], { stdio: "pipe" });
    instrumentInPlace(libraryPath, ["--entry", "env.fork", ...libraryMode]);
    // The program loads a plugin that forks and returns, which the default
    // traced-entries contract refuses.
    instrumentInPlace(programPath, ["--side-modules", "assume-all-entries-fork-returning", ...mode]);
    return { libraryPath, programPath, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
  } catch (error) {
    rmSync(dir, { recursive: true, force: true });
    throw error;
  }
}

export interface ForkSideCase {
  readonly name: string;
  readonly library: string;
  readonly main: string;
  readonly contains: readonly string[];
}

const MAIN_HEADER = `
  #include <dlfcn.h>
  #include <stdio.h>
  #include <stdlib.h>
  #include <sys/wait.h>
  #include <unistd.h>
  static void *open_library(const char *path) {
    void *lib = dlopen(path, RTLD_NOW);
    if (!lib) { fprintf(stderr, "dlopen failed: %s\\n", dlerror()); exit(2); }
    return lib;
  }
  static int reap(int pid) {
    int status = -1;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return -1;
    return WEXITSTATUS(status);
  }
`;

export const FORK_SIDE_CASES: readonly ForkSideCase[] = [
  {
    name: "a fork inside a side module resumes the library frame and the main frames above it",
    library: `
      extern int fork(void);
      int side_fork(int seed) {
        volatile int preserved = seed * 2;
        int pid = fork();
        if (preserved != seed * 2) return -100;
        return pid;
      }
    `,
    main: `${MAIN_HEADER}
      typedef int (*side_fork_fn)(int);
      int main(int argc, char **argv) {
        void *lib = open_library(argv[1]);
        side_fork_fn side_fork = (side_fork_fn)dlsym(lib, "side_fork");
        if (!side_fork) return 3;
        for (int i = 1; i <= 2; i++) {
          volatile int above = i + 40;
          int pid = side_fork(i);
          if (pid < 0) { printf("FAIL: pid=%d\\n", pid); return 4; }
          if (pid == 0) _exit(above);
          int status = reap(pid);
          printf("SIDE_FORK %d: %d\\n", i, status);
          if (status != i + 40) return 5;
        }
        if (dlclose(lib) != 0) return 8;
        puts("PASS");
        return 0;
      }
    `,
    contains: ["SIDE_FORK 1: 41", "SIDE_FORK 2: 42", "PASS"],
  },
  {
    name: "a fork in a main-program callback below a library frame resumes all three",
    library: `
      typedef int (*callback_fn)(int);
      int side_call(callback_fn callback, int seed) {
        volatile int local = seed + 7;
        int result = callback(seed);
        if (local != seed + 7) return -100;
        return result;
      }
    `,
    main: `${MAIN_HEADER}
      typedef int (*callback_fn)(int);
      typedef int (*side_call_fn)(callback_fn, int);
      static int forker(int seed) {
        volatile int inner = seed * 3;
        int pid = fork();
        if (inner != seed * 3) return -200;
        return pid;
      }
      int main(int argc, char **argv) {
        void *lib = open_library(argv[1]);
        side_call_fn side_call = (side_call_fn)dlsym(lib, "side_call");
        if (!side_call) return 3;
        volatile int above = 9;
        int pid = side_call(forker, 5);
        if (pid < 0) { printf("FAIL: pid=%d\\n", pid); return 4; }
        if (pid == 0) _exit(above + 20);
        int status = reap(pid);
        printf("CALLBACK_FORK: %d\\n", status);
        if (status != 29) return 5;
        puts("PASS");
        return 0;
      }
    `,
    contains: ["CALLBACK_FORK: 29", "PASS"],
  },
  {
    // dlopen runs the constructor before it returns, so the child resumes
    // the constructor and every frame up to dlopen's caller.
    name: "a fork in a library constructor resumes through dlopen",
    library: `
      extern int fork(void);
      static int init_pid = -1;
      __attribute__((constructor)) static void forking_init(void) {
        volatile int keep = 11;
        int pid = fork();
        if (keep != 11) pid = -100;
        init_pid = pid;
      }
      int side_init_pid(void) { return init_pid; }
    `,
    main: `${MAIN_HEADER}
      typedef int (*side_init_pid_fn)(void);
      int main(int argc, char **argv) {
        volatile int above = 6;
        void *lib = open_library(argv[1]);
        side_init_pid_fn side_init_pid = (side_init_pid_fn)dlsym(lib, "side_init_pid");
        if (!side_init_pid) return 3;
        int pid = side_init_pid();
        if (pid < 0) { printf("FAIL: pid=%d\\n", pid); return 4; }
        if (pid == 0) _exit(above + 30);
        int status = reap(pid);
        printf("INIT_FORK: %d\\n", status);
        if (status != 36) return 5;
        puts("PASS");
        return 0;
      }
    `,
    contains: ["INIT_FORK: 36", "PASS"],
  },
  {
    // Nothing in the library can be on a forking stack, but a fork copies its
    // state, so it is instrumented and an on-demand program loads it.
    name: "a library that never reaches fork keeps its state across a fork",
    library: `
      static int total;
      int side_add(int value) { return total += value; }
    `,
    main: `${MAIN_HEADER}
      typedef int (*side_add_fn)(int);
      int main(int argc, char **argv) {
        void *lib = open_library(argv[1]);
        side_add_fn side_add = (side_add_fn)dlsym(lib, "side_add");
        if (!side_add) return 3;
        side_add(30);
        int pid = fork();
        if (pid < 0) { printf("FAIL: pid=%d\\n", pid); return 4; }
        if (pid == 0) _exit(side_add(4));
        int status = reap(pid);
        printf("LEAF_LIBRARY: child %d parent %d\\n", status, side_add(1));
        puts("PASS");
        return 0;
      }
    `,
    contains: ["LEAF_LIBRARY: child 34 parent 31", "PASS"],
  },
];
