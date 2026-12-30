/**
 * GNU coreutils commands that walk or mutate a directory tree.
 *
 * Each case builds the same tree in tmpfs: a regular file, a hard link to
 * it, a subdirectory with a file, a symlink to the file, and a dangling
 * symlink. Every command runs through a shell, so the utilities exec from the
 * VFS as they do in a shell session. `chmod -R` once failed on every regular
 * file and every symlink here, which only a tree like this exposes.
 */
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";

const coreutils = tryResolveBinary("programs/coreutils/coreutils.wasm");
// Any POSIX shell will do; full builds have dash, the partial shell image bash.
const shell = tryResolveBinary("programs/dash.wasm")
  ?? tryResolveBinary("programs/bash/bash.wasm");

const UTILITIES = [
  "cat", "chgrp", "chmod", "chown", "cp", "du", "echo", "ln", "ls", "mkdir",
  "cut", "mv", "readlink", "rm", "sort", "stat", "test", "touch",
];

const MAKE_TREE = [
  "rm -rf /tmp/t /tmp/copy /tmp/moved",
  "mkdir -p /tmp/t/d",
  "echo data > /tmp/t/f",
  "ln /tmp/t/f /tmp/t/hard",
  "echo inner > /tmp/t/d/g",
  "ln -s f /tmp/t/l",
  "ln -s missing /tmp/t/dangling",
];

// One line per entry, sorted by name: name, octal mode, owner, type.
const DESCRIBE = (root: string) =>
  `cd ${root} && stat -c '%n %a %u:%g %F' . d d/g f hard l dangling | sort`;

function runShell(lines: string[]) {
  const execPrograms = new Map<string, string>();
  for (const name of UTILITIES) {
    execPrograms.set(`/bin/${name}`, coreutils!);
    execPrograms.set(`/usr/bin/${name}`, coreutils!);
  }
  return runCentralizedProgram({
    programPath: shell!,
    argv: ["sh", "-c", ["set -e", ...lines].join("\n")],
    env: ["PATH=/bin:/usr/bin", "HOME=/tmp", "LC_ALL=C"],
    execPrograms,
    timeout: 60_000,
  });
}

describe.skipIf(!coreutils || !shell)("GNU coreutils on a directory tree", () => {
  it("chmod -R changes files and directories and skips symlinks", async () => {
    const result = await runShell([
      ...MAKE_TREE,
      "chmod -R 700 /tmp/t",
      DESCRIBE("/tmp/t"),
      "chmod -R u+rw,go-rwx,a-x /tmp/t/d/g",
      "stat -c '%a %n' /tmp/t/d/g",
    ]);
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe([
      ". 700 0:0 directory",
      "d 700 0:0 directory",
      "d/g 700 0:0 regular file",
      "dangling 777 0:0 symbolic link",
      "f 700 0:0 regular file",
      "hard 700 0:0 regular file",
      "l 777 0:0 symbolic link",
      "600 /tmp/t/d/g",
      "",
    ].join("\n"));
  }, 90_000);

  it("chown -hR and chgrp -R change every entry, symlinks included", async () => {
    const result = await runShell([
      ...MAKE_TREE,
      "chown -hR 1000:1000 /tmp/t",
      DESCRIBE("/tmp/t"),
      "chgrp -R 2000 /tmp/t",
      "stat -c '%g %n' /tmp/t/d/g /tmp/t/f",
    ]);
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe([
      ". 755 1000:1000 directory",
      "d 755 1000:1000 directory",
      "d/g 644 1000:1000 regular file",
      "dangling 777 1000:1000 symbolic link",
      "f 644 1000:1000 regular file",
      "hard 644 1000:1000 regular file",
      "l 777 1000:1000 symbolic link",
      "2000 /tmp/t/d/g",
      "2000 /tmp/t/f",
      "",
    ].join("\n"));
  }, 90_000);

  it("cp -a preserves symlinks, hard links, modes and times", async () => {
    const result = await runShell([
      ...MAKE_TREE,
      "chmod 640 /tmp/t/f",
      "touch -d '2001-02-03 04:05:06' /tmp/t/f /tmp/t/d/g",
      "cp -a /tmp/t /tmp/copy",
      "readlink /tmp/copy/l /tmp/copy/dangling",
      "stat -c '%a %Y %n' /tmp/copy/f /tmp/copy/d/g",
      // The hard link survives as a link, not a second copy.
      'test "$(stat -c %i /tmp/copy/f)" = "$(stat -c %i /tmp/copy/hard)" && echo hard-link-kept',
      "cat /tmp/copy/l",
    ]);
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe([
      "f",
      "missing",
      "640 981173106 /tmp/copy/f",
      "644 981173106 /tmp/copy/d/g",
      "hard-link-kept",
      "data",
      "",
    ].join("\n"));
  }, 90_000);

  it("touch -h changes a symlink's time and leaves its target alone", async () => {
    const result = await runShell([
      ...MAKE_TREE,
      "touch -d '2001-02-03 04:05:06' /tmp/t/f",
      "touch -h -d '2010-01-01 00:00:00' /tmp/t/l /tmp/t/dangling",
      "stat -c '%Y %n' /tmp/t/f /tmp/t/l /tmp/t/dangling",
    ]);
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe([
      "981173106 /tmp/t/f",
      "1262304000 /tmp/t/l",
      "1262304000 /tmp/t/dangling",
      "",
    ].join("\n"));
  }, 90_000);

  it("mv, du, ls -R and rm -r handle the whole tree", async () => {
    const result = await runShell([
      ...MAKE_TREE,
      "mv /tmp/t /tmp/moved",
      "test ! -e /tmp/t && echo moved",
      "readlink /tmp/moved/l",
      // -l lists each hard link, so the result does not depend on readdir order.
      "du -al /tmp/moved | cut -f2 | sort",
      "ls -R /tmp/moved",
      "rm -r /tmp/moved",
      "test ! -e /tmp/moved && test ! -L /tmp/moved/dangling && echo removed",
    ]);
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe([
      "moved",
      "f",
      "/tmp/moved",
      "/tmp/moved/d",
      "/tmp/moved/d/g",
      "/tmp/moved/dangling",
      "/tmp/moved/f",
      "/tmp/moved/hard",
      "/tmp/moved/l",
      "/tmp/moved:",
      "d",
      "dangling",
      "f",
      "hard",
      "l",
      "",
      "/tmp/moved/d:",
      "g",
      "removed",
      "",
    ].join("\n"));
  }, 90_000);
});
