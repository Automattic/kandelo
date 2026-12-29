import { describe, expect, it } from "vitest";
import { negErrno } from "../src/host-file-records";

describe("negErrno", () => {
  it.each([
    ["EBADF", -9],
    ["EMFILE", -24],
    ["ENFILE", -23],
    ["EROFS", -30],
    ["ENOTSUP", -95],
    ["EOPNOTSUPP", -95],
  ])("maps a plain %s platform error", (name, expected) => {
    expect(negErrno(new Error(`${name}: backend failure`))).toBe(expected);
  });

  // The number in `code` is 22, 11, 8 and 7: EINVAL, EAGAIN, ENOEXEC and E2BIG.
  it.each([
    ["QuotaExceededError", -28],
    ["InvalidStateError", -5],
    ["NotFoundError", -2],
    ["NoModificationAllowedError", -5],
  ])("does not take the number of a DOMException for an errno: %s", (name, expected) => {
    expect(negErrno(new DOMException("", name))).toBe(expected);
  });

  it("knows Firefox's error for a full device", () => {
    expect(negErrno({ name: "NS_ERROR_FILE_NO_DEVICE_SPACE" })).toBe(-28);
  });

  it("preserves names and numeric Node errno values", () => {
    expect(negErrno({ code: "ENOSPC" })).toBe(-28);
    expect(negErrno({ code: "EDQUOT" })).toBe(-28);
    expect(negErrno({ errno: -2 })).toBe(-2);
  });

  it("uses EIO only for an unclassified error", () => {
    expect(negErrno(new Error("opaque backend failure"))).toBe(-5);
  });
});
