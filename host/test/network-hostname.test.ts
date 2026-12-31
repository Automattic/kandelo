import { describe, expect, it } from "vitest";
import { isKnownNotToExist, validateDnsHostname } from "../src/networking/hostname";

describe("network hostname parsing", () => {
  it("validates DNS wire lengths and preserves a trailing root dot", () => {
    const longestName = [63, 63, 63, 61]
      .map((length) => "a".repeat(length))
      .join(".");

    expect(() => validateDnsHostname("example.com")).not.toThrow();
    expect(() => validateDnsHostname("example.com.")).not.toThrow();
    expect(() => validateDnsHostname(longestName)).not.toThrow();
    expect(() => validateDnsHostname(`${longestName}.`)).not.toThrow();
  });

  it.each([
    `www.${"x".repeat(64)}.com`,
    [63, 63, 63, 62].map((length) => "x".repeat(length)).join("."),
    ".example.com",
    "example..com",
    "-example.com",
    "example-.com",
    "münich.example",
  ])("rejects the invalid DNS hostname %s", (hostname) => {
    expect(() => validateDnsHostname(hostname)).toThrow("ENOENT");
  });

  it("knows that .invalid has no computers, unless it is an alias", () => {
    for (const name of ["invalid", "a.INVALID", "a.invalid."]) expect(isKnownNotToExist(name)).toBe(true);
    for (const name of ["invalid.example", "xinvalid"]) expect(isKnownNotToExist(name)).toBe(false);
    expect(isKnownNotToExist("a.Invalid", { "a.invalid": "example.com" })).toBe(false);
  });
});
