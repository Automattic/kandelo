import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { ABI_VERSION } from "../../src/generated/abi";
import { stampFixtureAbiContract } from "./stamp-abi-contract";

/** Write a program with Wasm GC objects to `path`. It exits with 42. With
 * `fork` it can fork, and then Kandelo does not run it. */
export function writeGcProgram(path: string, { fork = false } = {}): void {
  const source = readFileSync(new URL("../fixtures/gc-objects.wat", import.meta.url), "utf8")
    .replace("(i32.const ABI)", `(i32.const ${ABI_VERSION})`)
    .replace(";; FORK", fork ? '(import "kernel" "kernel_fork" (func (param i32) (result i32)))' : "");
  writeFileSync(`${path}.wat`, source);
  // WHY not wat2wasm: WABT does not read these types.
  execFileSync("wasm-as", ["--enable-gc", "--enable-reference-types", "--enable-threads", "--enable-mutable-globals", `${path}.wat`, "-o", path], { stdio: "pipe" });
  stampFixtureAbiContract(path);
}
