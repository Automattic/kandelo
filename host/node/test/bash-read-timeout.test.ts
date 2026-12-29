import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

// Bash keeps its cleanup functions as unprototyped pointers and calls each
// with one argument. Some take none, and those calls trapped:
// `read -t` died with SIGILL (status 132) when its timeout expired, and so
// did `source file arg` and `fc -e` (docs/sdk-workarounds.md,
// `unprototyped-call`).
const bash = tryResolveBinary("programs/bash/bash.wasm");

describe.skipIf(bash === null)("bash cleanup functions", () => {
  it.each([
    // 142 is 128 + SIGALRM, what bash returns for an expired timeout.
    ["read -t, process substitution", "read -t 0.3 x < <(while :; do :; done)", 142, ""],
    ["read -t, FIFO", "mkfifo /tmp/f; exec 3<>/tmp/f; read -t 0.3 x <&3; echo rc=$?", 0, "rc=142\n"],
    ["source with arguments", "echo 'echo in $1' > /tmp/s; source /tmp/s one; echo rc=$? $#", 0, "in one\nrc=0 0\n"],
    ["fc -e", "set -o history; history -s 'echo hist'; fc -e true -1; echo rc=$?", 0, "rc=0\n"],
    ["a function's locals", "f() { local a=1; echo $a $#; }; a=0; f x y; echo $a $#", 0, "1 2\n0 0\n"],
  ])("%s", async (_name, command, exitCode, stdout) => {
    const result = await runCentralizedProgram({
      programPath: bash!, argv: ["bash", "-c", command],
      env: ["HOME=/tmp", "PATH=/usr/bin:/bin", "TMPDIR=/tmp"], timeout: 60_000,
    });
    expect({ exitCode: result.exitCode, stdout: result.stdout }).toEqual({ exitCode, stdout });
  }, 90_000);
});
