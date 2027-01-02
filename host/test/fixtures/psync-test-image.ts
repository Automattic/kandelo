import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../../images/vfs/scripts/vfs-image-helpers";
import { ABI_VERSION, EXTENSION_REQUEST_PSYNC_V1 } from "../../src/generated/abi";
import { PSYNC_IMPORT, PSYNC_MODULE } from "../../src/generated/program-extensions";
import { sharedMemoryProgramPath } from "../../src/program/shared-memory-program";
import { compileSdkFixture, stampFixtureAbiContract } from "../support/compile-sdk-fixture";

export const PSYNC_GUEST_PATH = "/bin/psync-semantics";
export const PSYNC_UNDECLARED_PATH = "/bin/psync-undeclared";
const VALID_SIGNATURE = "func (param i32 i32 i32) (result i32)";
const MALFORMED_IMPORTS = [
  ["version", "kandelo.psync.v2", PSYNC_IMPORT, VALID_SIGNATURE, "unsupported required program extension"],
  ["signature", PSYNC_MODULE, PSYNC_IMPORT, "func (param i64 i32 i32) (result i32)", "incompatible function signature"],
  ["name", PSYNC_MODULE, "__kandelo_psync_wrong", VALID_SIGNATURE, "unsupported import in program extension"],
  ["kind", PSYNC_MODULE, PSYNC_IMPORT, "global i32", "unsupported import in program extension"],
] as const;
export const PSYNC_REJECTED = MALFORMED_IMPORTS.map(([name, , , , reason]) =>
  ({ path: `/bin/psync-bad-${name}`, reason }));
const repository = fileURLToPath(new URL("../../../", import.meta.url));
export const PSYNC_FIXTURE = join(repository, "examples/psync_semantics_test.wasm");

/** The same bytes can be launched with either memory backend from a small image. */
export async function psyncTestImage(): Promise<Uint8Array> {
  const scratch = mkdtempSync(join(tmpdir(), "kandelo-psync-image-"));
  const fs = KandeloImageFs.create();
  try {
    const grouped = join(scratch, "psync.grouped.wasm");
    execFileSync(join(repository, "sdk/bin/wasm32-kandelo-shared-memory"), [
      PSYNC_FIXTURE, "-o", grouped,
    ], { cwd: repository, stdio: "pipe" });
    const ordinary = readFileSync(PSYNC_FIXTURE);
    const variant = sharedMemoryProgramPath(createHash("sha256").update(ordinary).digest("hex"));
    fs.mkdir("/bin", 0o755);
    fs.mkdir("/tmp", 0o1777);
    fs.writeFile(PSYNC_GUEST_PATH, ordinary, 0o755);
    const undeclared = compileSdkFixture(new URL("./psync-undeclared.c", import.meta.url), [
      `-DPSYNC_TEST_REQUEST=${EXTENSION_REQUEST_PSYNC_V1}`,
    ]);
    try {
      const bytes = readFileSync(undeclared.programPath);
      if (WebAssembly.Module.imports(new WebAssembly.Module(bytes)).some(({ module }) => module === PSYNC_MODULE)) {
        throw Error("The undeclared psync probe unexpectedly linked the import");
      }
      fs.writeFile(PSYNC_UNDECLARED_PATH, bytes, 0o755);
    } finally { undeclared.cleanup(); }
    for (const [name, module, functionName, descriptor] of MALFORMED_IMPORTS) {
      const wat = join(scratch, `bad-${name}.wat`);
      const wasm = join(scratch, `bad-${name}.wasm`);
      writeFileSync(wat, `(module
        (import "${module}" "${functionName}" (${descriptor}))
        (import "env" "memory" (memory 1 1024 shared))
        (global (export "__heap_base") i32 (i32.const 4096))
        (func (export "__abi_version") (result i32) i32.const ${ABI_VERSION})
        (func (export "_start"))
      )`);
      execFileSync("wat2wasm", ["--enable-threads", wat, "-o", wasm], { stdio: "pipe" });
      stampFixtureAbiContract(wasm);
      fs.writeFile(`/bin/psync-bad-${name}`, readFileSync(wasm), 0o755);
    }
    ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf("/")));
    fs.writeFile(variant, readFileSync(grouped), 0o755);
    return await fs.saveImage();
  } finally {
    fs.reset();
    rmSync(scratch, { recursive: true, force: true });
  }
}
