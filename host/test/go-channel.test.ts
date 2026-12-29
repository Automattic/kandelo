import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, expect, it } from "vitest";
import { ABI_SYSCALLS, ABI_VERSION, CH_ARGS, CH_SYSCALL } from "../src/generated/abi";
import { SYSCALL_SUBMIT2_IMPORT, SYSCALL_SUBMIT2_MODULE } from "../src/generated/program-extensions";
import { runCentralizedProgram } from "./centralized-test-helper";
import { stampFixtureAbiContract } from "./support/compile-sdk-fixture";

const directory = mkdtempSync(join(tmpdir(), "kandelo-go-channel-"));
afterAll(() => rmSync(directory, { recursive: true, force: true }));

// WHY not a Go program: go-sdk.test.ts has one, but only runs when somebody
// built Go's toolchain, so it did not notice when no Go program started.
it("starts a program that reads its channel's address as Go does", async () => {
  const numbers: Record<string, string | number> = {
    SUBMIT_MODULE: SYSCALL_SUBMIT2_MODULE, SUBMIT_IMPORT: SYSCALL_SUBMIT2_IMPORT,
    ABI: ABI_VERSION, SYSCALL: CH_SYSCALL, ARGS: CH_ARGS, EXIT_GROUP: ABI_SYSCALLS.ExitGroup,
  };
  const source = readFileSync(new URL("fixtures/go-channel.wat", import.meta.url), "utf8")
    .replace(/^;;.*$/gm, "").replace(/\b[A-Z]+(_[A-Z]+)?\b/g, (name) => String(numbers[name] ?? name));
  const wat = join(directory, "go-channel.wat"), programPath = join(directory, "go-channel.wasm");
  writeFileSync(wat, source);
  execFileSync("wat2wasm", ["--enable-threads", wat, "-o", programPath]);
  stampFixtureAbiContract(programPath);
  expect(await runCentralizedProgram({ programPath, timeout: 20_000 })).toMatchObject({ exitCode: 42, stderr: "" });
});
