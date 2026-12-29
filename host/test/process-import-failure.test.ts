import { expect, it } from "vitest";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { runExceptionReplayGuest, runWorkerImportGuest } from "./support/process-import-failure-guest";

it("escapes guest catch_all and reports the original error", async () => {
  const { messages, failure, syscalls } = await runWorkerImportGuest();
  expect(messages).toEqual([{ type: "ready", pid: 71 }]);
  expect(failure).toEqual({
    cause: "illegalInstruction",
    message: expect.stringContaining("kernel_fork reached without complete wasm-fork-instrument"),
  });
  expect(syscalls).not.toContain(ABI_SYSCALLS.Exit);
});

it("reports a platform failure even with an exit retirement marker", async () => {
  const { failure } = await runWorkerImportGuest(true);
  expect(failure?.message).toContain("kernel_fork reached without complete wasm-fork-instrument");
});

it("keeps a deliberate replay catchable and traps a missing recipe", () => {
  expect(runExceptionReplayGuest(1)).toEqual({ caught: true });
  expect(runExceptionReplayGuest(2)).toEqual({ trapped: true, diagnostic: "test broker: fork reference 2 is not an exception" });
});
