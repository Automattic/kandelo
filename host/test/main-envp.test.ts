import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

// C programs on macOS, Linux and the BSDs may define main with a third
// parameter, the environment (bash, make and Perl's miniperl do). On wasm32,
// clang gives only main(void) and main(int, char **) the entry names crt1
// calls, so the SDK's compiler plugin defines __main_argc_argv for a
// three-parameter main (sdk/src/plugin/KandeloCallTypes.cpp, MainEnvpPass).
// Before it did, such a program linked with a signature-mismatch warning
// and trapped when it started.
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
// Absolute path, never a bare `wasm32-kandelo-cc`: a bare name resolves through
// PATH and can pick up a different worktree's SDK.
const sdkCc = join(repoRoot, "sdk", "bin", "wasm32-kandelo-cc");
const forkInstrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");

const printEnvironment = `
#include <stdio.h>
#include <string.h>
static int report(int argc, char **argv, char **envp) {
  int found = 0;
  for (char **e = envp; *e; e++)
    if (!strcmp(*e, "KANDELO_ENVP=present")) found++;
  printf("argc=%d argv1=%s envp=%d\\n", argc, argc > 1 ? argv[1] : "-", found);
  return found == 1 ? 7 : 1;
}
`;

const sources = {
  prototyped: `${printEnvironment}
int main(int argc, char **argv, char **envp) { return report(argc, argv, envp); }
`,
  // bash's style: an unprototyped definition.
  "K&R": `${printEnvironment}
int main(argc, argv, envp) int argc; char **argv, **envp; {
  return report(argc, argv, envp);
}
`,
};

function build(dir: string, name: string, files: Record<string, string>, opt: string): string {
  const paths = Object.entries(files).map(([file, text]) => {
    const path = join(dir, file);
    writeFileSync(path, text);
    return path;
  });
  const program = join(dir, `${name}${opt}.wasm`);
  execFileSync(sdkCc, [opt, "-Wno-deprecated-non-prototype", ...paths, "-o", program], {
    cwd: repoRoot,
    stdio: "pipe",
  });
  return program;
}

async function run(program: string) {
  return runCentralizedProgram({
    programPath: program,
    argv: ["envp-test", "kandelo"],
    env: ["KANDELO_ENVP=present", "PATH=/bin"],
    useDefaultRootfs: false,
    timeout: 10_000,
  });
}

describe("main(argc, argv, envp)", () => {
  for (const [style, source] of Object.entries(sources)) {
    it.each(["-O0", "-O2"])(`${style} main receives the environment at %s`, async (opt) => {
      const dir = mkdtempSync(join(tmpdir(), "kandelo-main-envp-"));
      try {
        const result = await run(build(dir, "envp", { "envp.c": source }, opt));
        expect(result.stdout + result.stderr).toBe("argc=2 argv1=kandelo envp=1\n");
        expect(result.exitCode).toBe(7);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }, 60_000);
  }

  // wasm-fork-instrument binds the plugin's facts to functions by name, and
  // both the wrapper and main stand for the program's main there.
  it("main with envp can fork", async () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-main-envp-"));
    try {
      const program = build(
        dir,
        "fork",
        {
          "fork.c": `#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
int main(int argc, char **argv, char **envp) {
  const char *value = "missing";
  for (char **e = envp; *e; e++)
    if (!strncmp(*e, "KANDELO_ENVP=", 13)) value = *e + 13;
  pid_t pid = fork();
  if (pid < 0) return 2;
  if (pid == 0) {
    printf("child %s %s\\n", argv[1], value);
    fflush(stdout);
    _exit(5);
  }
  int status = 0;
  if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return 3;
  printf("parent %d\\n", WEXITSTATUS(status));
  return argc == 2 ? 7 : 4;
}
`,
        },
        "-O2",
      );
      // A host-SDK link is instrumented as the package installer does it.
      const instrumented = join(dir, "fork-instrumented.wasm");
      execFileSync(forkInstrument, [program, "-o", instrumented], { cwd: repoRoot, stdio: "pipe" });
      const result = await run(instrumented);
      expect(result.stdout + result.stderr).toBe("child kandelo present\nparent 5\n");
      expect(result.exitCode).toBe(7);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 60_000);

  // The plugin's definition is weak: a program that supplies its own
  // __main_argc_argv (as bash and make once did) keeps it.
  it("keeps a program's own __main_argc_argv", async () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-main-envp-"));
    try {
      const program = build(
        dir,
        "own-entry",
        {
          "envp.c": sources.prototyped,
          "entry.c": `#include <stdio.h>
extern int main(int, char **, char **);
extern char **environ;
int __main_argc_argv(int argc, char **argv) {
  puts("own entry");
  return main(argc, argv, environ);
}
`,
        },
        "-O2",
      );
      const result = await run(program);
      expect(result.stdout + result.stderr).toBe("own entry\nargc=2 argv1=kandelo envp=1\n");
      expect(result.exitCode).toBe(7);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 60_000);
});
