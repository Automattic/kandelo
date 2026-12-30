/**
 * Tests for bash running on the kandelo.
 *
 * Focuses on bash-specific features (bashisms) that dash does not implement,
 * to guard against bash-in-wasm regressions. POSIX-generic shell coverage
 * lives in dash.test.ts.
 */
import { describe, it, expect } from "vitest";
import { join, dirname } from "node:path";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";

const __dirname = dirname(fileURLToPath(import.meta.url));
const bashBinary =
  tryResolveBinary("programs/bash/bash.wasm") ??
  join(__dirname, "../../../../packages/registry/bash/bin/bash.wasm");

const hasBash = existsSync(bashBinary);

const bashEnv = [
  "HOME=/tmp",
  "PATH=/usr/local/bin:/usr/bin:/bin",
  "TMPDIR=/tmp",
  "TERM=dumb",
];

describe.skipIf(!hasBash)("bash shell", () => {
  it("runs echo via -c", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "echo hello world"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("hello world");
  });

  // Kandelo's bash is built without loadable builtins (build-bash.sh), so
  // `enable -f` says dynamic loading is not available instead of trying.
  it("reports that loadable builtins are not available", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "enable -f /tmp/nosuch.so nosuch"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(2);
    expect(result.stderr).toContain("dynamic loading not available");
  });

  it("supports [[ ... ]] extended test", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "if [[ 5 -gt 3 && foo == foo ]]; then echo yes; fi"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("yes");
  });

  it("supports =~ regex match", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        's="abc123"; if [[ $s =~ ^[a-z]+([0-9]+)$ ]]; then echo ${BASH_REMATCH[1]}; fi',
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("123");
  });

  it("supports indexed arrays", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        "arr=(one two three); echo ${arr[1]} ${#arr[@]}",
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("two 3");
  });

  it("supports associative arrays", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        'declare -A h=([a]=1 [b]=2 [c]=3); echo ${h[b]}',
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("2");
  });

  it("supports brace expansion (numeric range)", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "echo {1..5}"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("1 2 3 4 5");
  });

  it("supports brace expansion (comma list)", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "echo pre-{a,b,c}-post"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("pre-a-post pre-b-post pre-c-post");
  });

  it("supports case-modification parameter expansion", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "s=hello; echo ${s^^} ${s^}"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("HELLO Hello");
  });

  it("supports substring expansion", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "s=abcdefgh; echo ${s:2:3}"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("cde");
  });

  it("supports C-style for loop", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        "for ((i=0; i<3; i++)); do echo $i; done",
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("0\n1\n2");
  });

  it("supports $'...' ANSI-C quoting", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "printf '%s' $'a\\tb\\nc'"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("a\tb\nc");
  });

  it("exposes history and bind builtins", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        "type history >/dev/null && type bind >/dev/null && echo y",
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("y");
  });

  it("can restore and enumerate dynamically enabled builtins", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: [
        "bash",
        "-c",
        [
          'test "$(type -t printf)" = builtin',
          "builtin enable -n printf",
          'test "$(type -t printf)" != builtin',
          "builtin enable printf",
          'test "$(type -t printf)" = builtin',
          "printf() { echo shadowed; }",
          "builtin enable compgen unset",
          "saw_compgen= saw_unset=",
          "for cmd in $(builtin compgen -A builtin); do",
          '  case "$cmd" in',
          "    compgen) saw_compgen=yes ;;",
          "    unset) saw_unset=yes ;;",
          "  esac",
          '  builtin unset -f "$cmd"',
          '  builtin enable "$cmd"',
          "done",
          'test "$saw_compgen" = yes',
          'test "$saw_unset" = yes',
          'test "$(type -t compgen)" = builtin',
          'test "$(type -t complete)" = builtin',
          'test "$(type -t unset)" = builtin',
          'test "$(type -t printf)" = builtin',
          'printf "shell-builtins-ready\\n"',
        ].join("\n"),
      ],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("shell-builtins-ready");
    expect(result.stderr).toBe("");
  });

  it("exits with the correct status", async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", "exit 11"],
      env: bashEnv,
      timeout: 20_000,
    });
    expect(result.exitCode).toBe(11);
  });
});

const coreutilsBinary = tryResolveBinary("programs/coreutils/coreutils.wasm");

describe.skipIf(!hasBash || !coreutilsBinary)("bash + coreutils exec", () => {
  function bashExec(cmd: string, captureForkCount = false) {
    const execPrograms = new Map<string, string>();
    for (const name of ["cat", "chmod", "echo", "true", "false", "ls", "sed"]) {
      execPrograms.set(`/bin/${name}`, coreutilsBinary!);
      execPrograms.set(`/usr/bin/${name}`, coreutilsBinary!);
    }
    return runCentralizedProgram({
      programPath: bashBinary,
      argv: ["bash", "-c", cmd],
      env: bashEnv,
      execPrograms,
      timeout: 20_000,
      captureForkCount,
    });
  }

  // WHY: on Kandelo a forked child replays the shell's call stack in a new
  // instance before it can exec; the bash patch starts external commands
  // outside pipelines, with their file redirections, with the non-forking
  // posix_spawn instead (patches/0001-spawn-external-commands.patch).
  it("starts external commands without forking", async () => {
    const result = await bashExec(
      "/bin/true; /bin/echo spawned 2>/dev/null; cat </dev/null >/tmp/out 2>&1; true",
      true,
    );
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout.trim()).toBe("spawned");
    expect(result.forkCountSamples?.length).toBeGreaterThan(0);
    expect(result.forkCountSamples?.every((count) => count === 0n)).toBe(true);
  });

  it("still reports what the fork path reports", async () => {
    const result = await bashExec([
      "/bin/nonexistent; echo status=$?",
      "printf 'echo no-shebang\\n' >/tmp/ns; chmod +x /tmp/ns; /tmp/ns; echo status=$?",
      "echo x >/tmp/clobber; set -C; echo y >/tmp/clobber; echo status=$?; set +C",
      "/bin/echo bad 2>&9; echo status=$?",
    ].join("\n"));
    expect(result.stdout).toBe([
      "status=127",
      "no-shebang",
      "status=0",
      "status=1",
      "status=1",
      "",
    ].join("\n"));
    expect(result.stderr).toContain("No such file or directory");
    expect(result.stderr).toContain("cannot overwrite existing file");
    expect(result.stderr).toContain("Bad file descriptor");
  });
});
