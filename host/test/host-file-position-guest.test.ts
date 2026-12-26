/**
 * The position of a host file, seen by a C program: append, seek, truncate
 * and create on a mounted host directory.
 */
import { execFileSync } from "node:child_process";
import {
  closeSync, existsSync, mkdtempSync, openSync, readFileSync, rmSync, statSync, writeFileSync, writeSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";

import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary, tryResolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const cc = join(repoRoot, "sdk/bin/wasm32posix-cc");
const buildDir = mkdtempSync(join(tmpdir(), "kandelo-host-file-position-"));
const programPath = join(buildDir, "host-file-position.wasm");
const ready = existsSync(cc) && existsSync(join(repoRoot, "sysroot/lib/libc.a"))
  && tryResolveBinary("kandelo_image_module32.wasm") !== null;

const SOURCE = String.raw`
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

static int position(int fd) { return (int)lseek(fd, 0, SEEK_CUR); }

int main(int argc, char **argv) {
    if (argc > 1) {
        int log = open("/work/shared", O_WRONLY | O_APPEND);
        for (int i = 0; i < 2000; i++) {
            char line[32];
            int n = snprintf(line, sizeof line, "guest %04d\n", i);
            if (write(log, line, n) != n) { perror("append"); return 1; }
        }
        return 0;
    }
    struct stat st;
    int fd = open("/work/log", O_WRONLY | O_APPEND);
    int n = (int)write(fd, "+one", 4);
    printf("append %d %s at %d\n", n, n < 0 ? strerror(errno) : "ok", position(fd));
    printf("pwrite %d at %d\n", (int)pwrite(fd, "S", 1, 0), position(fd));
    printf("end-2 %d\n", (int)lseek(fd, -2, SEEK_END));

    /* The append bit is the kernel's: it can change on an open file. */
    fcntl(fd, F_SETFL, 0);
    lseek(fd, 1, SEEK_SET);
    printf("write %d at %d\n", (int)write(fd, "E", 1), position(fd));

    signal(SIGXFSZ, SIG_IGN);
    fstat(fd, &st);
    struct rlimit limit = { (rlim_t)st.st_size + 2, RLIM_INFINITY };
    setrlimit(RLIMIT_FSIZE, &limit);
    lseek(fd, 0, SEEK_END);
    n = (int)write(fd, "four", 4);
    printf("limited %d then %d %s\n", n, (int)write(fd, "x", 1), strerror(errno));
    close(fd);

    chmod("/work/read-only", 04755);
    fd = open("/work/read-only", O_RDONLY | O_TRUNC);
    fstat(fd, &st);
    printf("truncated size %d mode %o\n", (int)st.st_size, (unsigned)st.st_mode & 07777);
    printf("still read-only %d\n", (int)write(fd, "x", 1));
    close(fd);

    umask(0);
    fd = open("/work/new", O_RDWR | O_CREAT, 0751);
    fstat(fd, &st);
    printf("created mode %o\n", (unsigned)st.st_mode & 07777);
    printf("exclusive %d\n", open("/work/new", O_RDWR | O_CREAT | O_EXCL, 0600));
    fd = open("/work/new", O_RDWR | O_CREAT, 0600);
    fstat(fd, &st);
    printf("opened mode %o\n", (unsigned)st.st_mode & 07777);
    return 0;
}
`;

async function run(args: string[] = [], during: (work: string) => Promise<void> = async () => {}) {
  const files = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  files.mkdir("/work", 0o755);
  const rootfsImage = await files.saveImage();
  files.reset();
  const work = mkdtempSync(join(tmpdir(), "kandelo-file-position-"));
  for (const [name, content] of [["log", "seed"], ["read-only", "full"], ["shared", ""]] as const) {
    writeFileSync(join(work, name), content);
  }
  let output = "";
  const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const host = new NodeKernelHost({
    rootfsImage,
    extraMounts: [{ mountPoint: "/work", hostPath: work }],
    onStdout: collect,
    onStderr: collect,
  });
  try {
    await host.init();
    const program = new Uint8Array(readFileSync(programPath)).buffer;
    const [status] = await Promise.all([host.spawn(program, ["host-file-position", ...args]), during(work)]);
    expect(status, output).toBe(0);
    return {
      lines: output.trimEnd().split("\n"),
      read: (name: string) => readFileSync(join(work, name), "utf8"),
      mode: (name: string) => statSync(join(work, name)).mode & 0o777,
      work,
    };
  } finally {
    await host.destroy();
  }
}

afterAll(() => rmSync(buildDir, { recursive: true, force: true }));

describe.skipIf(!ready)("the position of a host file", () => {
  const works: string[] = [];
  afterEach(() => {
    for (const work of works.splice(0)) rmSync(work, { recursive: true, force: true });
  });
  beforeAll(() => {
    const source = join(buildDir, "host-file-position.c");
    writeFileSync(source, SOURCE);
    execFileSync(cc, ["-O2", source, "-o", programPath], { stdio: "pipe" });
  }, 120_000);

  it("belongs to the kernel", async () => {
    const { lines, read, mode, work } = await run();
    works.push(work);
    expect(lines).toEqual([
      "append 4 ok at 8",
      "pwrite 1 at 8",
      "end-2 6",
      "write 1 at 2",
      "limited 2 then -1 File too large",
      "truncated size 0 mode 755",
      "still read-only -1",
      "created mode 751",
      "exclusive -1",
      "opened mode 751",
    ]);
    expect(read("log")).toBe("SEed+onefo");
    // The guest's mode never reaches the host's file.
    expect(mode("new")).toBe(0o600);
  }, 60_000);

  it("lets a guest and a host program append to one file at the same time", async () => {
    let native = 0;
    const { read, work } = await run(["shared"], async (directory) => {
      const fd = openSync(join(directory, "shared"), "a");
      try {
        // Until the guest has written its last line, or for a fixed number of
        // lines if it never does.
        while (native < 200_000 && !readFileSync(join(directory, "shared"), "utf8").includes("guest 1999\n")) {
          for (let i = 0; i < 20; i++) writeSync(fd, `host ${native++}\n`);
          await new Promise((resolve) => setImmediate(resolve));
        }
      } finally {
        closeSync(fd);
      }
    });
    works.push(work);
    const lines = read("shared").trimEnd().split("\n");
    const guest = lines.filter((line) => line.startsWith("guest "));
    const host = lines.filter((line) => line.startsWith("host "));
    expect(guest).toEqual(Array.from({ length: 2000 }, (_, i) => `guest ${String(i).padStart(4, "0")}`));
    expect(host).toEqual(Array.from({ length: native }, (_, i) => `host ${i}`));
    expect(lines).toHaveLength(2000 + native);
    // Both really wrote during the same time.
    expect(lines.indexOf(guest[0]!)).toBeLessThan(lines.lastIndexOf(host.at(-1)!));
    expect(lines.indexOf(host[0]!)).toBeLessThan(lines.lastIndexOf(guest.at(-1)!));
  }, 60_000);
});
