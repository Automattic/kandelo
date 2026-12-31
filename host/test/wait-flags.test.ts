/**
 * <sys/wait.h> offers only the flags that the kernel takes. Linux has three
 * more, for children made by clone(). A program that uses one of them if it is
 * defined would get EINVAL.
 *
 * WHY TypeScript: the test only runs the SDK's compiler.
 */
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";
import { sdkTool } from "./support/sdk-tool";

const sdkBin = join(dirname(fileURLToPath(import.meta.url)), "../../sdk/bin");

it.each(["wasm32", "wasm64"] as const)("%s programs find no flag that waitpid() refuses", (arch) => {
  const source = `#include <sys/wait.h>
    ${["__WNOTHREAD", "__WALL", "__WCLONE"].map((flag) => `#ifdef ${flag}\n#error ${flag}\n#endif`).join("\n")}
    int flags = WNOHANG | WUNTRACED | WSTOPPED | WEXITED | WCONTINUED | WNOWAIT;`;
  expect(() => execFileSync(join(sdkBin, sdkTool(arch, "cc")), ["-D_GNU_SOURCE", "-fsyntax-only", "-x", "c", "-"],
    { input: source, stdio: "pipe" })).not.toThrow();
});
