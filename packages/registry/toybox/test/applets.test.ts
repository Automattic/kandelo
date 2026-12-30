import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

// The toybox applets these tests run, and the coreutils programs their
// scripts use, at the paths the rootfs installs them.
const TOYBOX: Record<string, string> = {
  ps: "/bin/ps",
  pgrep: "/usr/bin/pgrep",
  pkill: "/usr/bin/pkill",
  kill: "/bin/kill",
  killall: "/usr/bin/killall",
  pidof: "/usr/bin/pidof",
  pwdx: "/usr/bin/pwdx",
  setsid: "/usr/bin/setsid",
  watch: "/usr/bin/watch",
  xxd: "/usr/bin/xxd",
  getopt: "/usr/bin/getopt",
  flock: "/usr/bin/flock",
  cpio: "/usr/bin/cpio",
  rev: "/usr/bin/rev",
  uuidgen: "/usr/bin/uuidgen",
  dos2unix: "/usr/bin/dos2unix",
  unix2dos: "/usr/bin/unix2dos",
  hostname: "/bin/hostname",
  fallocate: "/usr/bin/fallocate",
  fsync: "/usr/bin/fsync",
  mountpoint: "/usr/bin/mountpoint",
  sha3sum: "/usr/bin/sha3sum",
  crc32: "/usr/bin/crc32",
  unicode: "/usr/bin/unicode",
};
const COREUTILS = ["sleep", "cat", "wc", "mkdir"];

const dash = tryResolveBinary("programs/dash.wasm");
const coreutils = tryResolveBinary("programs/coreutils/coreutils.wasm");
const applets = Object.fromEntries(
  Object.keys(TOYBOX).map((name) => [name, tryResolveBinary(`programs/toybox/${name}.wasm`)]),
);
const artifactsAvailable = !!dash && !!coreutils && Object.values(applets).every(Boolean);

async function runScript(lines: string[]): Promise<{ exitCode: number; lines: string[]; stderr: string }> {
  // WHY: the default rootfs supplies /bin/sh for setsid and watch, while this
  // test's resolved fixtures supply the programs under test. Mapping them
  // explicitly keeps the test off network-backed lazy rootfs artifacts.
  const execPrograms = new Map<string, string>();
  for (const [name, path] of Object.entries(TOYBOX)) execPrograms.set(path, applets[name]!);
  for (const name of COREUTILS) {
    execPrograms.set(`/bin/${name}`, coreutils!);
    execPrograms.set(`/usr/bin/${name}`, coreutils!);
  }
  const result = await runCentralizedProgram({
    programPath: dash!,
    argv: ["dash", "-c", lines.join("\n")],
    env: ["PATH=/bin:/usr/bin", "HOME=/tmp"],
    execPrograms,
    timeout: 150_000,
  });
  return {
    exitCode: result.exitCode,
    lines: result.stdout.split("\n").map((line) => line.trim()).filter(Boolean),
    stderr: result.stderr,
  };
}

describe.skipIf(!artifactsAvailable)("toybox process tools", () => {
  it("find, signal and report processes as Homebrew's brew test needs", async () => {
    const { exitCode, lines } = await runScript([
      "pgrep -P $$; echo \"NO_CHILD_RC=$?\"",
      "sleep 30 & child=$!; echo \"CHILD=$child\"",
      "pgrep -P $$; echo \"MATCH_RC=$?\"",
      "ps -p \"$child\" -o pid,ni; echo \"PS_RC=$?\"",
      "pidof sleep; echo \"PIDOF_RC=$?\"",
      // brew test's cleanup: pkill -P, then pkill -9 -P for what is left.
      "pkill -P $$; echo \"PKILL_RC=$?\"; wait \"$child\"; echo \"TERM_WAIT=$?\"",
      "ps -o pid= -p \"$child\"; echo \"REAPED_RC=$?\"",
      "sleep 30 & child=$!",
      "pkill -9 -P $$; echo \"PKILL9_RC=$?\"; wait \"$child\"; echo \"KILL_WAIT=$?\"",
      "pkill -9 -P $$; echo \"PKILL9_NONE_RC=$?\"",
      "sleep 30 & child=$!",
      "kill -s TERM \"$child\"; echo \"KILL_RC=$?\"; wait \"$child\"; echo \"KILL_TERM_WAIT=$?\"",
      "sleep 30 & child=$!",
      "killall sleep; echo \"KILLALL_RC=$?\"; wait \"$child\"; echo \"KILLALL_WAIT=$?\"",
      "pwdx $$",
      "setsid -w sh -c 'echo IN_SESSION'",
      // watch quits when its stdin hangs up, so hold stdin open with a pipe.
      "sleep 5 | watch -n 0.1 -t -e false; echo \"WATCH_RC=$?\"",
    ]);

    expect(exitCode).toBe(0);
    expect(lines[0]).toBe("NO_CHILD_RC=1");
    const child = Number(lines.find((line) => line.startsWith("CHILD="))?.slice(6));
    expect(Number.isInteger(child) && child > 0).toBe(true);
    expect(lines).toContain("MATCH_RC=0");
    expect(lines.some((line) => /^PID\s+NI$/.test(line))).toBe(true);
    expect(lines.some((line) => new RegExp(`^${child}\\s+0$`).test(line))).toBe(true);
    expect(lines).toContain("PS_RC=0");
    expect(lines).toContain("PIDOF_RC=0");
    // pgrep and pidof each print the child once; the reaped probe prints nothing.
    expect(lines.filter((line) => line === String(child))).toHaveLength(2);
    expect(lines).toContain("PKILL_RC=0");
    expect(lines).toContain("TERM_WAIT=143");
    expect(lines).toContain("REAPED_RC=1");
    expect(lines).toContain("PKILL9_RC=0");
    expect(lines).toContain("KILL_WAIT=137");
    expect(lines).toContain("PKILL9_NONE_RC=1");
    expect(lines).toContain("KILL_RC=0");
    expect(lines).toContain("KILL_TERM_WAIT=143");
    expect(lines).toContain("KILLALL_RC=0");
    expect(lines).toContain("KILLALL_WAIT=143");
    expect(lines.some((line) => /^\d+: \/$/.test(line))).toBe(true);
    expect(lines).toContain("IN_SESSION");
    expect(lines.some((line) => line.includes("Exit status 1"))).toBe(true);
    // watch restores the terminal on exit, so its escape sequences precede
    // the next line.
    expect(lines.some((line) => line.endsWith("WATCH_RC=1"))).toBe(true);
  }, 200_000);
});

describe.skipIf(!artifactsAvailable)("toybox file and text utilities", () => {
  it("produce the results their upstream documents", async () => {
    const { exitCode, lines } = await runScript([
      "printf abc | xxd",
      "printf 616263 | xxd -r -p; echo",
      "getopt -o ab: -- -a -b x y",
      "( flock 9 && echo LOCKED ) 9>/tmp/lock",
      "cd /tmp && echo hi > f1 && echo f1 | cpio -o -H newc > a.cpio && mkdir x && cd x"
        + " && cpio -i < ../a.cpio && echo \"CPIO=$(cat f1)\"; cd /",
      "printf 'abc\\n' | rev",
      "uuidgen",
      "printf 'a\\r\\n' | dos2unix | xxd -p",
      "printf 'a\\n' | unix2dos | xxd -p",
      "echo \"HOST=$(hostname)\"",
      "fallocate -l 4096 /tmp/g && echo \"SIZE=$(wc -c < /tmp/g)\"",
      "fsync /tmp/g; echo \"FSYNC_RC=$?\"",
      "mountpoint -q /; echo \"ROOT_MP=$?\"",
      "mountpoint -q /usr; echo \"USR_MP=$?\"",
      "printf abc | sha3sum",
      "printf abc | crc32",
      "unicode U+41",
    ]);

    expect(exitCode).toBe(0);
    expect(lines).toContain("00000000: 6162 63                                  abc");
    expect(lines).toContain("abc");
    expect(lines).toContain("-a -b 'x' -- 'y'");
    expect(lines).toContain("LOCKED");
    expect(lines).toContain("CPIO=hi");
    expect(lines).toContain("cba");
    expect(lines.some((line) => /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(line)))
      .toBe(true);
    expect(lines).toContain("610a");
    expect(lines).toContain("610d0a");
    expect(lines.some((line) => /^HOST=\S+$/.test(line))).toBe(true);
    expect(lines).toContain("SIZE=4096");
    expect(lines).toContain("FSYNC_RC=0");
    expect(lines).toContain("ROOT_MP=0");
    expect(lines).toContain("USR_MP=1");
    // SHA3-224 and CRC-32 of "abc", the published test vectors.
    expect(lines).toContain("e642824c3f8cf24ad09234ee7d3c766fc9a3a5168d0c94ad73b46fdf  -");
    expect(lines).toContain("352441c2");
    expect(lines).toContain("U+0041 : A");
  }, 200_000);
});
