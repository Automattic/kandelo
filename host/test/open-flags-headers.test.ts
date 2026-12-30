/**
 * POSIX.1-2024 has <stdlib.h>, <unistd.h> and <sys/mman.h> define some flags of
 * open(). They must not declare open() itself, as on macOS, Linux and the
 * BSDs: programs that include them name variables of their own so.
 *
 * WHY TypeScript: the test only runs the SDK's compiler.
 */
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { sdkTool } from "./support/sdk-tool";

const sdkBin = join(dirname(fileURLToPath(import.meta.url)), "../../sdk/bin");
const check = (arch: "wasm32" | "wasm64", source: string) => execFileSync(
  join(sdkBin, sdkTool(arch, "cc")), ["-D_GNU_SOURCE", "-Wall", "-Werror", "-fsyntax-only", "-x", "c", "-"],
  { input: source, stdio: "pipe" },
);

/** What <fcntl.h> defines of them, except the three that are other names. */
const FLAGS = `O_RDONLY O_WRONLY O_RDWR O_CREAT O_EXCL O_NOCTTY O_TRUNC O_APPEND O_NONBLOCK O_DSYNC O_SYNC O_RSYNC
  O_DIRECTORY O_NOFOLLOW O_CLOEXEC O_CLOFORK O_ASYNC O_DIRECT O_LARGEFILE O_NOATIME O_PATH O_TMPFILE O_NDELAY O_ACCMODE`.split(/\s+/);

describe.each(["wasm32", "wasm64"] as const)("%s headers", (arch) => {
  describe.each([
    ["stdlib.h", "O_APPEND O_CLOEXEC O_CLOFORK O_DSYNC O_NOCTTY O_RDWR O_RSYNC O_SYNC"],
    ["unistd.h", "O_CLOEXEC O_CLOFORK"],
    // O_WRONLY, O_CLOEXEC and O_CLOFORK belong to the option of typed memory.
    ["sys/mman.h", "O_RDONLY O_RDWR O_CREAT O_EXCL O_TRUNC"],
  ])("<%s>", (header, list) => {
    const listed = list.split(" ");

    it("defines the flags that POSIX lists for it, and no others", () => {
      expect(() => check(arch, `
        #include <${header}>
        #if defined(_POSIX_TYPED_MEMORY_OBJECTS) && _POSIX_TYPED_MEMORY_OBJECTS > 0
        #error typed memory needs more flags in <sys/mman.h>
        #endif
        ${FLAGS.map((flag) => `#if${listed.includes(flag) ? "n" : ""}def ${flag}\n#error ${flag}\n#endif`).join("\n")}
      `)).not.toThrow();
    });

    it("leaves the names of functions alone", () => {
      expect(() => check(arch, `#include <${header}>\nchar *open, *openat, *creat, *fcntl;`)).not.toThrow();
    });

    it("agrees with <fcntl.h>", () => {
      // WHY a comparison: the compiler says nothing of two values in the
      // system's own headers.
      const values = (when: string) => `enum { ${listed.map((flag) => `${when}_${flag} = ${flag}`).join(", ")} };`;
      for (const [first, second] of [[header, "fcntl.h"], ["fcntl.h", header]]) {
        expect(() => check(arch, `
          #include <${first}>
          ${values("first")}
          #include <${second}>
          ${values("then")}
          ${listed.map((flag) => `_Static_assert(first_${flag} == then_${flag}, "${flag}");`).join("\n")}
        `)).not.toThrow();
      }
    });

    it("lets a program ask for O_WRONLY whether it has <fcntl.h>", () => {
      // As NetHack and other old programs do.
      expect(() => check(arch, `
        #include <${header}>
        #ifndef O_WRONLY
        #include <fcntl.h>
        #endif
        int f(const char *path) { return open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644); }
      `)).not.toThrow();
    });
  });
});
