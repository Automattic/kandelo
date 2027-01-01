/**
 * What the kernel keeps for a host file, seen by a C program on a mounted host
 * directory: its position, how it is created and truncated, and its metadata.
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
import { resolveBinary, tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const cc = join(repoRoot, "sdk/bin/wasm32-kandelo-cc");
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
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

static void show(const char *label, const struct stat *st) {
    printf("%s %o %u:%u\n", label, (unsigned)st->st_mode & 07777, st->st_uid, st->st_gid);
}

static int metadata(void) {
    struct stat st, other;
    char byte = 'x';
    int fd = open("/work/meta", O_RDWR | O_CREAT, 0640);
    fstat(fd, &st);
    show("created", &st);
    link("/work/meta", "/work/alias");
    chmod("/work/alias", 06755);
    fstat(fd, &st);
    show("through a hard link", &st);
    write(fd, &byte, 1);
    stat("/work/meta", &st);
    show("written", &st);
    fchmod(fd, 04711);
    chown("/work/meta", 1000, -1);
    stat("/work/alias", &st);
    show("chowned", &st);

    struct timespec times[2] = { { -5, 123456789 }, { 1000000000, 1 } };
    utimensat(AT_FDCWD, "/work/meta", times, 0);
    chmod("/work/meta", 0600);
    fstat(fd, &st);
    printf("times %lld.%09ld %lld.%09ld\n", (long long)st.st_atim.tv_sec, st.st_atim.tv_nsec,
        (long long)st.st_mtim.tv_sec, st.st_mtim.tv_nsec);
    pwrite(fd, "xyz", 3, 1);
    fstat(fd, &st);
    printf("written since %d\n", st.st_mtim.tv_sec > 1000000000 && st.st_ctim.tv_sec >= st.st_mtim.tv_sec);

    symlink("meta", "/work/symlink");
    lchown("/work/symlink", 7, 8);
    lstat("/work/symlink", &st);
    stat("/work/symlink", &other);
    printf("symlink %u:%u target %u:%u\n", st.st_uid, st.st_gid, other.st_uid, other.st_gid);

    mkdir("/work/dir", 0751);
    chown("/work/dir", 5, 6);
    rename("/work/dir", "/work/moved");
    stat("/work/moved", &st);
    show("renamed directory", &st);
    stat("/work", &other);
    printf("one device %d\n", st.st_dev == other.st_dev && st.st_dev != 0);

    unlink("/work/meta");
    stat("/work/alias", &st);
    show("one name left", &st);
    rename("/work/alias", "/work/alias");
    stat("/work/alias", &st);
    show("renamed to itself", &st);
    unlink("/work/alias");
    close(fd);
    close(open("/work/meta", O_WRONLY | O_CREAT, 0644));
    stat("/work/meta", &st);
    show("made again", &st);
    return 0;
}

/* What a guest sets through a descriptor reaches the open file, whatever its names now are. */
static int renamed(void) {
    struct stat st;
    struct timespec times[2] = { { 1000, 5 }, { 2000, 6 } };
    int fd = open("/work/old", O_RDWR | O_CREAT, 0640);
    write(fd, "x", 1);
    rename("/work/old", "/work/new");
    close(open("/work/old", O_WRONLY | O_CREAT, 0600));
    printf("set %d\n", futimens(fd, times));
    stat("/work/new", &st);
    printf("new %lld\n", (long long)st.st_mtime);
    stat("/work/old", &st);
    printf("old %d\n", st.st_mtime == 2000);

    fchown(fd, 1000, 1001);
    unlink("/work/new");
    fstat(fd, &st);
    show("without a name", &st);
    times[1].tv_sec = 3000;
    printf("set %d\n", futimens(fd, times));
    fchmod(fd, 0751);
    fstat(fd, &st);
    show("changed", &st);
    printf("times %lld %lld, %d names\n", (long long)st.st_atime, (long long)st.st_mtime, (int)st.st_nlink);

    int dir = open("/work", O_RDONLY | O_DIRECTORY);
    printf("directory %d", futimens(dir, times));
    stat("/work", &st);
    printf(" %lld\n", (long long)st.st_mtime);
    return 0;
}

/* An empty path names nothing, and with AT_EMPTY_PATH the descriptor itself. */
static int empty_path(void) {
    struct stat st;
    struct timespec times[2] = { { 1000, 0 }, { 2000, 0 } };
    for (int i = 0; i < 2; i++) {
        const char *name = i ? "/tmp/empty" : "/work/empty";
        close(open(name, O_WRONLY | O_CREAT, 0640));
        int fd = open(name, O_PATH);
        for (int flags = 0; flags <= AT_EMPTY_PATH; flags += AT_EMPTY_PATH) {
            errno = 0;
            printf("%d%d", utimensat(fd, "", times, flags), errno == ENOENT);
            printf(" %d%d", fchmodat(fd, "", 0600, flags), errno == ENOENT);
            printf(" %d%d", fchownat(fd, "", 5, 6, flags), errno == ENOENT);
            printf(" %d%d, ", faccessat(fd, "", R_OK, flags), errno == ENOENT);
            fstat(fd, &st);
            printf("%d ", st.st_mtime == 2000);
            show("is", &st);
        }
        printf("without a path %d\n", utimensat(fd, 0, times, 0) == -1 && errno == EBADF);
    }
    return 0;
}

/* A path tells the host only through the kernel which mapped file it names. */
static int mapped(void) {
    chdir("/work");
    int fd = open("mapped", O_RDWR | O_CREAT, 0600);
    char fill[64];
    memset(fill, 'a', sizeof fill);
    write(fd, fill, sizeof fill);
    symlink("../work/mapped", "the-link");
    char *map = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (map == MAP_FAILED) { perror("mmap"); return 1; }
    close(fd);
    map[5] = 'B';
    map[50] = 'C';
    if (truncate("the-link", 16)) { perror("the-link"); return 1; }
    map[6] = 'D';
    munmap(map, 4096);
    return 0;
}

static int position(int fd) { return (int)lseek(fd, 0, SEEK_CUR); }

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "metadata") == 0) return metadata();
    if (argc > 1 && strcmp(argv[1], "empty") == 0) return empty_path();
    if (argc > 1 && strcmp(argv[1], "renamed") == 0) return renamed();
    if (argc > 1 && strcmp(argv[1], "mapped") == 0) return mapped();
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
  const host = new NodeComputer({
    extraMounts: [{ mountPoint: "/work", hostPath: work }],
    onStdout: collect,
    onStderr: collect,
  });
  try {
    await host.start({ from: rootfsImage });
    const program = new Uint8Array(readFileSync(programPath)).buffer;
    const [status] = await Promise.all([host.spawn(program, ["host-file-position", ...args]).then(({ exit }) => exit), during(work)]);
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

describe.skipIf(!ready)("a host file", () => {
  const works: string[] = [];
  afterEach(() => {
    for (const work of works.splice(0)) rmSync(work, { recursive: true, force: true });
  });
  beforeAll(() => {
    const source = join(buildDir, "host-file-position.c");
    writeFileSync(source, SOURCE);
    execFileSync(cc, ["-O2", source, "-o", programPath], { stdio: "pipe" });
  }, 120_000);

  it("has its position in the kernel", async () => {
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

  it("shares its mode, owner and times between every name and handle, and keeps them from the host", async () => {
    const { lines, mode, work } = await run(["metadata"]);
    works.push(work);
    expect(lines).toEqual([
      "created 640 0:0",
      "through a hard link 6755 0:0",
      "written 755 0:0",
      "chowned 711 1000:0",
      "times -5.123456789 1000000000.000000001",
      "written since 1",
      "symlink 7:8 target 1000:0",
      "renamed directory 751 5:6",
      "one device 1",
      "one name left 600 1000:0",
      "renamed to itself 600 1000:0",
      "made again 644 0:0",
    ]);
    expect(mode("meta")).toBe(0o600);
  }, 60_000);

  it("is the same open file after it is renamed or removed", async () => {
    const { lines, work } = await run(["renamed"]);
    works.push(work);
    expect(lines).toEqual([
      "set 0",
      "new 2000",
      "old 0",
      "without a name 640 1000:1001",
      "set 0",
      "changed 751 1000:1001",
      "times 1000 3000, 0 names",
      "directory 0 3000",
    ]);
    expect(statSync(join(work, "old")).mtimeMs).not.toBe(2_000_000);
  }, 60_000);

  it("is what an empty path names with AT_EMPTY_PATH only, as in the kernel's own file systems", async () => {
    const { lines, work } = await run(["empty"]);
    works.push(work);
    const each = [
      "-11 -11 -11 -11, 0 is 640 0:0",
      "00 00 00 00, 1 is 600 5:6",
      "without a path 1",
    ];
    expect(lines).toEqual([...each, ...each]);
  }, 60_000);

  it("keeps the length a path gave it while it is mapped", async () => {
    const { read, work } = await run(["mapped"]);
    works.push(work);
    expect(read("mapped")).toBe("aaaaaBDaaaaaaaaa");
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
