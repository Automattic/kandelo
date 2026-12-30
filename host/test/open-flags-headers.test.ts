/**
 * POSIX.1-2024 has <stdlib.h>, <unistd.h> and <sys/mman.h> define flags of
 * open(). They must not declare open() itself, as on macOS, Linux and the
 * BSDs: programs that include them name variables of their own so.
 *
 * WHY TypeScript: the test only runs the SDK's compiler.
 */
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const sdkBin = join(dirname(fileURLToPath(import.meta.url)), "../../sdk/bin");
const check = (arch: string, source: string) => execFileSync(
  join(sdkBin, `${arch}posix-cc`), ["-D_GNU_SOURCE", "-Wall", "-Werror", "-fsyntax-only", "-x", "c", "-"],
  { input: source, stdio: "pipe" },
);

describe.each(["wasm32", "wasm64"])("%s headers", (arch) => {
  it.each([
    ["stdlib.h", "O_APPEND O_CLOEXEC O_CLOFORK O_DSYNC O_NOCTTY O_RDWR O_RSYNC O_SYNC"],
    ["unistd.h", "O_CLOEXEC O_CLOFORK"],
    ["sys/mman.h", "O_RDONLY O_RDWR O_WRONLY O_CLOEXEC O_CLOFORK O_CREAT O_EXCL O_TRUNC"],
  ])("<%s> defines open flags and leaves the names of functions alone", (header, flags) => {
    const all = flags.split(" ");
    const values = `{ ${all.join(", ")} }`;
    expect(() => check(arch, `
      #include <${header}>
      char *open, *openat, *creat, *fcntl;
      static const int before[] = ${values};
      const int *use(void) { return before; }
    `)).not.toThrow();
    // <fcntl.h> has the same values, whichever is included first.
    for (const headers of [[header, "fcntl.h"], ["fcntl.h", header]]) {
      expect(() => check(arch, `
        ${headers.map((name) => `#include <${name}>\n`).join("")}
        int f(const char *path) { return open(path, ${all.join(" | ")}); }
      `)).not.toThrow();
    }
  });

  // NetHack includes <fcntl.h> only where O_WRONLY is undefined.
  it.each(["stdlib.h", "unistd.h"])("<%s> doesn't suggest that open() is declared", (header) => {
    expect(() => check(arch, `
      #include <${header}>
      #if defined O_RDONLY || defined O_WRONLY
      #error "defined without open()"
      #endif
    `)).not.toThrow();
  });
});
