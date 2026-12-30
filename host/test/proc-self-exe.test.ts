import { beforeAll, describe, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { resolveBinary, tryResolveBinary } from "../src/binary-resolver";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { CentralizedKernelWorker } from "../src/kernel-worker";
import {
  makeHostScratchTempRoot,
  runCentralizedProgram,
} from "./centralized-test-helper";

/**
 * `/proc/self/exe` is the open file the running image was executed through
 * (`Process::exe` in the kernel) -- through a real worker and a real
 * fork-instrumented guest.
 *
 * - It used to be `argv[0]`: whatever the caller put there, which named a
 *   different file or none. An exec here passes an `argv[0]` that is not the
 *   path, and the link still names the file.
 * - Linux keeps that file for the life of the image: the exec'd program
 *   unlinks its own file and still opens and reads itself.
 * - A program the host supplied as bytes has no file in the namespace. The
 *   kernel holds a host handle onto the host's bytes -- never a copy -- and the
 *   link says what Linux says of an executable with no names: ` (deleted)`.
 * - On a machine whose files all come from an image, path calls run in the
 *   program's own Worker, which cannot reach the host's bytes. A call that
 *   needs them goes to the kernel Worker instead of failing.
 * - Opening `/proc/self/fd/N` opens the file descriptor N refers to, not the
 *   path the link reads as: the executable above, an unlinked file or a pipe
 *   has none.
 * - A fork child runs the same image, so it inherits the same executable;
 *   every fork below reports it from the child.
 */

const repoRoot = join(import.meta.dirname, "..", "..");
const cc = join(repoRoot, "sdk", "bin", "wasm32posix-cc");
const instrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
// Under `<repoRoot>/target`, so the guest reaches the real host file through
// NodePlatformIO rather than an in-kernel tmpfs shadowing `/tmp`.
const buildDir = makeHostScratchTempRoot("kandelo-proc-self-exe-");
const programPath = join(buildDir, "proc-self-exe.wasm");

// Both artifacts come from ordinary provisioning (`scripts/build-musl.sh`,
// `./run.sh setup`); without them the suite has nothing to run against.
const artifactsMissing =
  !existsSync(join(repoRoot, "sysroot", "lib", "libc.a"))
  || tryResolveBinary("kernel.wasm") === null;

const ENXIO = 6;

const SOURCE = `
  #define _GNU_SOURCE
  #include <errno.h>
  #include <fcntl.h>
  #include <dirent.h>
  #include <stdio.h>
  #include <string.h>
  #include <sys/mman.h>
  #include <sys/socket.h>
  #include <sys/stat.h>
  #include <sys/wait.h>
  #include <unistd.h>

  static void report(const char *who) {
    char link[512];
    ssize_t n = readlink("/proc/self/exe", link, sizeof link - 1);
    if (n < 0) { printf("%s readlink failed\\n", who); return; }
    link[n] = 0;
    unsigned char magic[4] = {0};
    int fd = open("/proc/self/exe", O_RDONLY);
    ssize_t got = fd >= 0 ? pread(fd, magic, sizeof magic, 0) : -1;
    if (fd >= 0) close(fd);
    printf("%s exe=%s magic=%s\\n", who, link,
           got == 4 && memcmp(magic, "\\0asm", 4) == 0 ? "wasm" : "bad");
  }

  static int fork_and_report(void) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) return 4;
    if (pid == 0) { report("fork-child"); fflush(stdout); _exit(0); }
    int status = 0;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return 5;
    return WEXITSTATUS(status);
  }

  static void metadata(const char *call, int result, const struct stat *st) {
    if (result != 0) printf("%s errno=%d\\n", call, errno);
    else printf("%s size=%lld\\n", call, (long long)st->st_size);
  }

  /* Every path call that can name the executable's file. */
  static int name_every_way(void) {
    struct stat st;
    struct statx stx;
    char link[64];
    metadata("stat", stat("/proc/self/exe", &st), &st);
    metadata("fstatat", fstatat(AT_FDCWD, "/proc/self/exe", &st, 0), &st);
    int result = statx(AT_FDCWD, "/proc/self/exe", 0, STATX_SIZE, &stx);
    st.st_size = stx.stx_size;
    metadata("statx", result, &st);
    printf("access errno=%d\\n", access("/proc/self/exe", R_OK) == 0 ? 0 : errno);
    int fd = open("/proc/self/exe", O_RDONLY);
    if (fd < 0) { printf("open errno=%d\\n", errno); return 0; }
    metadata("fstat", fstat(fd, &st), &st);
    metadata("empty path", fstatat(fd, "", &st, AT_EMPTY_PATH), &st);
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    metadata("fd link", stat(link, &st), &st);
    int linked = open(link, O_RDONLY);
    if (linked < 0) printf("fd link open errno=%d\\n", errno);
    else metadata("fd link open", fstat(linked, &st), &st);
    close(linked);
    /* A handed-over call leaves nothing behind: the next descriptor is free. */
    int next = open("/proc/self/exe", O_RDONLY);
    printf("next descriptor %+d\\n", next - fd);
    return 0;
  }

  /* Open the link of a descriptor and read from what it gives. */
  static void reopen(const char *what, int fd, int flags) {
    char link[64], bytes[4] = {0};
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    int linked = open(link, flags);
    if (linked < 0) { printf("%s errno=%d\\n", what, errno); return; }
    ssize_t n = read(linked, bytes, 3);
    /* A description of its own leaves the first one's position alone. */
    printf("%s read=%.*s position=%d\\n", what, n > 0 ? (int)n : 0, bytes,
           (int)lseek(fd, 0, SEEK_CUR));
    close(linked);
  }

  /* Descriptors of objects that no path reaches, or never did. */
  static int open_links(void) {
    static const char *const files[] = {"/tmp/unlinked", "/work/unlinked"};
    for (int i = 0; i < 2; i++) {
      int fd = open(files[i], O_RDWR | O_CREAT, 0600);
      if (fd < 0 || write(fd, "file", 4) != 4 || unlink(files[i]) != 0) return 20;
      reopen(files[i], fd, O_RDONLY);
      reopen("truncated", fd, O_RDWR | O_TRUNC);
      struct stat st;
      metadata("file", fstat(fd, &st), &st);
      close(fd);
    }
    static const char *const dirs[] = {"/tmp/removed", "/work/removed"};
    for (int i = 0; i < 2; i++) {
      struct stat st, linked;
      char link[64];
      if (mkdir(dirs[i], 0700) != 0) return 21;
      int fd = open(dirs[i], O_RDONLY | O_DIRECTORY);
      if (fd < 0 || rmdir(dirs[i]) != 0) return 22;
      snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
      int dir = open(link, O_RDONLY | O_DIRECTORY);
      if (dir < 0) { printf("%s errno=%d\\n", dirs[i], errno); continue; }
      if (fstat(fd, &st) != 0 || fstat(dir, &linked) != 0) return 23;
      printf("%s same=%d\\n", dirs[i], st.st_dev == linked.st_dev && st.st_ino == linked.st_ino);
      close(dir);
      close(fd);
    }
    int memfd = memfd_create("links", 0);
    if (memfd < 0 || write(memfd, "memory", 6) != 6) return 24;
    reopen("memfd", memfd, O_RDONLY);
    int ends[2];
    if (pipe(ends) != 0 || write(ends[1], "pipe", 4) != 4) return 25;
    reopen("pipe", ends[1], O_RDONLY);
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) != 0) return 26;
    reopen("socket", pair[0], O_RDWR);
    char link[64];
    snprintf(link, sizeof link, "/dev/fd/%d", memfd);
    int duplicate = open(link, O_RDONLY);
    if (lseek(memfd, 1, SEEK_SET) != 1) return 27;
    /* /dev/fd/N duplicates N, so the two share one position. */
    printf("/dev/fd position=%d\\n", (int)lseek(duplicate, 0, SEEK_CUR));
    return 0;
  }

  int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "links") == 0) return open_links();
    if (argc > 1 && strcmp(argv[1], "names") == 0) return name_every_way();
    if (argc > 1 && strcmp(argv[1], "fork") == 0) {
      report("host-launched");
      return fork_and_report();
    }
    if (argc > 2 && strcmp(argv[1], "exec") == 0) {
      report("host-launched");
      int forked = fork_and_report();
      if (forked != 0) return forked;
      fflush(stdout);
      execl(argv[2], "not-the-path", "execd", argv[2], (char *)0);
      return 9;
    }
    if (argc > 2 && strcmp(argv[1], "execd") == 0) {
      if (unlink(argv[2]) != 0) return 10;
      report("execd");
      return fork_and_report();
    }
    return 1;
  }
`;

/** Append a custom section of `size` zero bytes, named outside the fork namespace. */
function padded(bytes: Uint8Array, size: number): Uint8Array {
  const uleb = (value: number): number[] => {
    const out: number[] = [];
    do {
      let byte = value & 0x7f;
      value = Math.floor(value / 128);
      if (value !== 0) byte |= 0x80;
      out.push(byte);
    } while (value !== 0);
    return out;
  };
  const name = new TextEncoder().encode("padding");
  const head = [...uleb(name.length), ...name];
  const header = new Uint8Array([0, ...uleb(head.length + size), ...head]);
  const out = new Uint8Array(bytes.length + header.length + size);
  out.set(bytes, 0);
  out.set(header, bytes.length);
  return out;
}

/** Run the probe, supplied as bytes, on a machine whose files all come from an image. */
async function runOnImage(argv: string[], directSyscalls: boolean) {
  const files = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  let rootfsImage: Uint8Array;
  try {
    files.mkdir("/tmp", 0o1777);
    files.mkdir("/work", 0o755);
    rootfsImage = await files.saveImage();
  } finally {
    files.reset();
  }
  let stdout = "";
  let stderr = "";
  const host = new NodeKernelHost({
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
  }, {
    directSyscalls,
  });
  await host.start({ from: rootfsImage });
  try {
    const status = await (await host.spawn(new Uint8Array(readFileSync(programPath)).buffer, argv)).exit;
    return { status, stdout, stderr, counts: await internals(host).getDirectSyscallCounts() };
  } finally {
    await host.destroy();
  }
}

describe.skipIf(artifactsMissing)("/proc/self/exe", () => {
  beforeAll(() => {
    mkdirSync(buildDir, { recursive: true });
    const source = join(buildDir, "proc-self-exe.c");
    writeFileSync(source, SOURCE);
    execFileSync(cc, ["-O2", source, "-o", programPath], { stdio: "pipe" });
    const output = `${programPath}.instrumented`;
    execFileSync(instrument, [programPath, "-o", output], { stdio: "pipe" });
    renameSync(output, programPath);
  }, 120_000);

  it("names and opens the executed file, after an argv[0] that is not it and an unlink", async () => {
    // The exec target is a copy, because the exec'd image unlinks it.
    const target = join(buildDir, "proc-self-exe-target.wasm");
    copyFileSync(programPath, target);
    const result = await runCentralizedProgram({
      programPath,
      argv: ["proc-self-exe", "exec", target],
      timeout: 60_000,
      io: new NodePlatformIO(),
    });
    const out = `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`;
    expect(result.exitCode, out).toBe(0);
    // The host supplied these bytes: no name in the namespace.
    expect(result.stdout, out).toContain("host-launched exe=proc-self-exe (deleted) magic=wasm");
    // A fork child runs the same image, so it has the same executable.
    expect(result.stdout, out).toContain("fork-child exe=proc-self-exe (deleted) magic=wasm");
    // The exec'd image names the file it was executed through, not its
    // `argv[0]` ("not-the-path"), and still reads it after unlinking it.
    expect(result.stdout, out).toContain(`execd exe=${target} magic=wasm`);
    expect(existsSync(target), "the exec'd image unlinked its own file").toBe(false);
    // ...and a fork from that image inherits the unlinked file too.
    expect(result.stdout, out).toContain(`fork-child exe=${target} magic=wasm`);
  }, 90_000);

  it.each([true, false])("names a host-supplied program on a machine booted from an image, with direct syscalls %s", async directSyscalls => {
    const { status, stdout, stderr, counts } = await runOnImage(["proc-self-exe", "names"], directSyscalls);
    const size = `size=${readFileSync(programPath).length}`;
    expect({ status, stdout, stderr }).toEqual({
      status: 0,
      stdout: [
        `stat ${size}`, `fstatat ${size}`, `statx ${size}`, "access errno=0",
        `fstat ${size}`, `empty path ${size}`, `fd link ${size}`,
        `fd link open ${size}`, "next descriptor +1", "",
      ].join("\n"),
      stderr: "",
    });
    // The calls did start in the program's Worker, or were never meant to.
    const opens = counts?.find(({ nr }) => nr === ABI_SYSCALLS.Open);
    if (directSyscalls) expect(opens?.fallback, JSON.stringify(opens)).toBeGreaterThan(0);
  }, 60_000);

  it.each([true, false])("opens /proc/self/fd/N of files no path reaches, with direct syscalls %s", async directSyscalls => {
    const { status, stdout, stderr } = await runOnImage(["proc-self-exe", "links"], directSyscalls);
    expect({ status, stdout, stderr }).toEqual({
      status: 0,
      stdout: [
        "/tmp/unlinked read=fil position=4", "truncated read= position=4", "file size=0",
        "/work/unlinked read=fil position=4", "truncated read= position=4", "file size=0",
        "/tmp/removed same=1", "/work/removed same=1",
        "memfd read=mem position=6",
        "pipe read=pip position=-1",
        `socket errno=${ENXIO}`,
        "/dev/fd position=1", "",
      ].join("\n"),
      stderr: "",
    });
  }, 60_000);

  it("holds a host-supplied program by reference: kernel memory does not grow by its size", async () => {
    // The same program twice, padded by 1 MiB and by 96 MiB of a custom
    // section outside the fork namespace. If the kernel copied the program
    // anywhere -- at attach, or when a fork child inherits it -- its memory,
    // which never shrinks, would grow by at least the padding. What a run grows the kernel by is measured against
    // the small program's run, so the comparison is about the program's size
    // and nothing else.
    const run = async (padding: number) => {
      const path = join(buildDir, `proc-self-exe-${padding}.wasm`);
      writeFileSync(path, padded(new Uint8Array(readFileSync(programPath)), padding));
      let kernel: CentralizedKernelWorker | undefined;
      let bytesAtLaunch = 0;
      const result = await runCentralizedProgram({
        programPath: path,
        argv: ["proc-self-exe-big", "fork"],
        timeout: 60_000,
        io: new NodePlatformIO(),
        onKernelReady: (readyKernel) => {
          kernel = readyKernel;
          bytesAtLaunch = readyKernel.kernelMemoryBytes;
        },
      });
      const out = `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`;
      expect(result.exitCode, out).toBe(0);
      expect(result.stdout, out).toContain("host-launched exe=proc-self-exe-big (deleted) magic=wasm");
      expect(result.stdout, out).toContain("fork-child exe=proc-self-exe-big (deleted) magic=wasm");
      const kernelBytes = kernel!.kernelMemoryBytes;
      return { kernelBytes, grownBytes: kernelBytes - bytesAtLaunch };
    };
    const big = 96 * 1024 * 1024;
    const small = await run(1024 * 1024);
    const large = await run(big);
    // The whole kernel is smaller than the program, so no copy of it exists
    // there, and running it and a fork grew the kernel no
    // more than running the small program did, give or take a few pages.
    expect(large.kernelBytes, `kernel memory ${large.kernelBytes} bytes`).toBeLessThan(big);
    expect(
      large.grownBytes - small.grownBytes,
      `the 96 MiB program grew the kernel ${large.grownBytes} bytes, the 1 MiB one ${small.grownBytes}`,
    ).toBeLessThan(1024 * 1024);
  }, 180_000);
});
