import { expect, it } from "vitest";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { runExceptionReplayGuest, runWorkerImportGuest } from "./support/process-import-failure-guest";

it.each([
  ["loader-range", "__wasm_dlopen_prepare bytes: memory range"],
  ["wasi-stub", "Unimplemented WASI env import: missing_wasi_service"],
  ["wasi-range", "syscall result 9007199254740993 cannot be represented exactly"],
] as const)("%s escapes guest catch_all and reports the original error", async (mode, diagnostic) => {
  const { messages, syscalls } = await runWorkerImportGuest(mode);
  expect(messages).toEqual([
    { type: "ready", pid: 71 },
    expect.objectContaining({
      type: "error",
      importFailureTrap: "unreachable",
      message: expect.stringContaining(diagnostic),
    }),
  ]);
  expect(syscalls.map(call => call.number)).not.toContain(ABI_SYSCALLS.Exit);
});

it("reports a platform failure even with an exit retirement marker", async () => {
  const { messages } = await runWorkerImportGuest("loader-range", true);
  expect(messages).toEqual([
    { type: "ready", pid: 71 },
    expect.objectContaining({
      type: "error",
      importFailureTrap: "unreachable",
      message: expect.stringContaining("__wasm_dlopen_prepare bytes: memory range"),
    }),
  ]);
});

it("keeps a deliberate replay catchable and traps a missing recipe", () => {
  expect(runExceptionReplayGuest(1)).toEqual({ caught: true });
  expect(runExceptionReplayGuest(2)).toEqual({ trapped: true, diagnostic: "unknown exception recipe 2" });
});

it("reports WasiExit as a clean exit with its original status", async () => {
  const { messages, syscalls } = await runWorkerImportGuest("wasi-exit");
  expect(messages).toEqual([
    { type: "ready", pid: 71 },
    { type: "exit", pid: 71, status: 23 },
  ]);
  expect(syscalls.at(-1)).toEqual({ number: ABI_SYSCALLS.Exit, arg0: 23 });
});
