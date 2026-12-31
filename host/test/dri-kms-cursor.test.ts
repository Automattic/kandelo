import { expect, it } from "vitest";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "./centralized-test-helper";
import { DEVICE_GROUPS } from "./support/device-groups";

it("runs Linux KMS cursor ioctls through the guest channel on Node", async () => {
  const result = await runCentralizedProgram({
    programPath: fileURLToPath(new URL("./fixtures/kms-cursor.wasm", import.meta.url)),
    argv: ["kms-cursor"], uid: 1000, gid: 1000, groups: DEVICE_GROUPS, grouped: true,
  });
  expect(result.exitCode, result.stderr + result.stdout).toBe(0);
  expect(result.stdout).toContain("kms-cursor: ok");
}, 30_000);


it("preserves open cursor buffers and their pixels across a real guest exec", async () => {
  const programPath = fileURLToPath(new URL("./fixtures/kms-cursor.wasm", import.meta.url));
  const result = await runCentralizedProgram({
    programPath, argv: ["kms-cursor", "exec"], uid: 1000, gid: 1000, groups: DEVICE_GROUPS, grouped: true,
    execPrograms: new Map([["/bin/kms-cursor", programPath]]),
  });
  expect(result.exitCode, result.stderr + result.stdout).toBe(0);
  expect(result.stdout).toContain("kms-cursor-exec: ok");
}, 30_000);

it("preserves the parent's cursor across child CLOEXEC and a failed spawn launch", async () => {
  const programPath = fileURLToPath(new URL("./fixtures/kms-cursor.wasm", import.meta.url));
  const result = await runCentralizedProgram({
    programPath, argv: ["kms-cursor", "spawn"], uid: 1000, gid: 1000, groups: DEVICE_GROUPS, grouped: true,
    execPrograms: new Map([["/bin/kms-cursor", programPath]]),
  });
  expect(result.exitCode, result.stderr + result.stdout).toBe(0);
  expect(result.stdout).toContain("kms-cursor-spawn: ok");
}, 30_000);
