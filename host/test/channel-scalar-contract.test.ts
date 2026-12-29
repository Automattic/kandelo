import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import { channelResultKind } from "../src/channel-scalar-contract";
import { ABI_SYSCALLS, CHANNEL_SCALAR_SLOT_CONTRACTS } from "../src/generated/abi";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const wasmApiSource = ["wasm_api.rs", "wasm_api/mapping_calls.rs"]
  .map((file) => readFileSync(join(repoRoot, "crates/kernel/src", file), "utf8"))
  .join("\n");
const kernelWorkerSource = readFileSync(
  join(repoRoot, "host/src/kernel-worker.ts"),
  "utf8",
);
const sharedScalarSource = readFileSync(
  join(repoRoot, "crates/shared/src/channel_scalar.rs"),
  "utf8",
);

function hostExactI64Slots(): string[] {
  return Object.entries(CHANNEL_SCALAR_SLOT_CONTRACTS)
    .flatMap(([syscall, slots]) =>
      Object.entries(slots)
        .filter(([, kind]) => kind === "i64")
        .map(([index]) => `${Number(syscall)}:${Number(index)}`)
    )
    .sort();
}

describe("channel scalar-slot contract", () => {
  it("generates exact and pointer result kinds from the shared table", () => {
    expect(channelResultKind(ABI_SYSCALLS.Seek)).toBe("i64");
    expect(channelResultKind(ABI_SYSCALLS.Time)).toBe("i64");
    expect(channelResultKind(ABI_SYSCALLS.Mmap)).toBe("process-address");
    expect(channelResultKind(ABI_SYSCALLS.Brk)).toBe("process-address");
    expect(channelResultKind(ABI_SYSCALLS.Mremap)).toBe("process-address");
    expect(channelResultKind(ABI_SYSCALLS.Getpid)).toBe("i32");
  });

  it("routes every live Rust exact-i64 consumer through the declared helper", () => {
    const latentStubs = new Set([
      ABI_SYSCALLS.Readahead,
      ABI_SYSCALLS.Fadvise,
      ABI_SYSCALLS.SyncFileRange,
    ]);
    const expectedLive = hostExactI64Slots()
      .filter((slot) => !latentStubs.has(Number(slot.split(":")[0])))
      .sort();
    const liveConsumers = Array.from(
      wasmApiSource.matchAll(
        /channel_scalar::i64_argument\((\d+),\s*args,\s*(\d+)\)/g,
      ),
      (match) => `${Number(match[1])}:${Number(match[2])}`,
    ).sort();

    expect(liveConsumers).toEqual(expectedLive);
  });

  it("keeps exact results and pointers whole", () => {
    expect(kernelWorkerSource).not.toMatch(
      /syscallNr === SYS_LLSEEK && i ===/,
    );
    expect(kernelWorkerSource).toContain(
      "BigInt.asUintN(64, rawRetVal)",
    );
    expect(kernelWorkerSource).toContain("publicationRetVal");
    expect(kernelWorkerSource).not.toContain(
      "channelReturnValueForPublication",
    );
    expect(wasmApiSource).toContain("dispatch_channel_result");
    expect(wasmApiSource).toContain("(82, ChannelResultKind::I32)");
    expect(wasmApiSource).not.toMatch(
      /(?:46|48|66|126)\s*=>[^,\\n]*as\s+i32/,
    );
    expect(sharedScalarSource).toContain(
      "assert_eq!(\n        argument_kind(syscall_number, index)",
    );
  });
});
