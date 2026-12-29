import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";
import { SessionRoom } from "../../test/support/session-room";

describe("virtual network interface ioctls", () => {
  it.each([
    {
      arch: "wasm32",
      ifreqSize: 32,
    },
    {
      arch: "wasm64",
      ifreqSize: 40,
    },
  ] as const)(
    "honors interface and guest-memory contracts for $arch",
    async ({ arch, ifreqSize }) => {
      const room = await SessionRoom.open(1);
      const fixture = compileSdkFixture(new URL("../../../programs/ifhwaddr.c", import.meta.url), [], { arch });
      const program = Uint8Array.from(readFileSync(fixture.programPath)).buffer;
      const result = await room.run(0, program, ["ifhwaddr"])
        .finally(async () => { fixture.cleanup(); await room.close(); });

      expect(result.exitCode).toBe(0);
      expect(result.stdout).not.toContain("FAIL:");
      expect(result.stdout).toContain(`ifreq-size: ${ifreqSize}`);
      expect(result.stdout).toContain("ifconf: lo=127.0.0.1 eth0=10.89.0.1");
      expect(result.stdout).toContain("eth0-address: 10.89.0.1");
      expect(result.stdout).toContain(
        "libc-name-to-index: lo=1 eth0=2 missing=0 errno=19",
      );
      expect(result.stdout).toContain("libc-invalid-index: errno=6");
      expect(result.stdout).toContain("nameindex: lo=1");
      expect(result.stdout).toContain("nameindex: eth0=2");
      expect(result.stdout).toContain(
        "PASS: virtual interface ioctl and libc contracts",
      );

      const macMatch = result.stdout.match(
        /eth0-mac: ([0-9a-f]{2}(?::[0-9a-f]{2}){5})/,
      );
      expect(macMatch).not.toBeNull();

      const firstOctet = parseInt(macMatch![1].split(":")[0], 16);
      expect(firstOctet & 0x02).toBe(0x02);
      expect(firstOctet & 0x01).toBe(0x00);
    },
    120_000,
  );
});
