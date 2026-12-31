import { describe, expect, it } from "vitest";
import {
  ABI_SYSCALLS,
  CHANNEL_SCALAR_SLOT_CONTRACTS,
  POSIX_NGROUPS_MAX,
  SYSCALL_ARGS,
} from "../src/generated/abi";

describe("host process-pointer width", () => {
  it("uses process-size group counts and complete vector descriptors", () => {
    for (const syscall of [ABI_SYSCALLS.Getgroups, ABI_SYSCALLS.Setgroups]) {
      expect(CHANNEL_SCALAR_SLOT_CONTRACTS[syscall]?.[0]).toBe("process-size");
      expect(SYSCALL_ARGS[syscall]?.[0]?.size).toEqual({
        type: "arg",
        argIndex: 0,
        multiplier: 4,
      });
    }
    expect(SYSCALL_ARGS[ABI_SYSCALLS.Getgroups]?.[0]?.copyOutLength).toEqual({
      type: "return-value",
      multiplier: 4,
      maxValue: POSIX_NGROUPS_MAX,
    });
  });
});
