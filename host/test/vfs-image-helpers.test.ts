import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { createServer } from "node:net";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  sourceDateEpochMilliseconds,
  walkAndWrite,
} from "../../images/vfs/scripts/vfs-image-helpers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { KANDELO_REFERENCE_EPOCH_SECONDS } from "../src/generated/abi";
import { assertVfsImageCapacityMetadata } from "../../web-libs/kandelo-session/src/vfs-capacity";

/**
 * The fixture is the producer that ships: these helpers are
 * `images/vfs/scripts/vfs-image-helpers`, and every builder that calls them
 * writes with `KandeloImageFs`.
 */

function withSourceTree(run: (root: string) => void): void {
  const root = mkdtempSync(join(tmpdir(), "vfs-walk-source-"));
  try {
    mkdirSync(join(root, "nested"));
    writeFileSync(join(root, "keep.txt"), "kept");
    writeFileSync(join(root, "skip.txt"), "skipped");
    writeFileSync(join(root, "nested", "tool"), "tool");
    chmodSync(join(root, "nested"), 0o710);
    chmodSync(join(root, "nested", "tool"), 0o751);
    symlinkSync("keep.txt", join(root, "alias"));
    run(root);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

describe("walkAndWrite", () => {
  it("copies files, directories, modes, and requested symlinks while honoring exclusions", () => {
    withSourceTree((root) => {
      const fs = KandeloImageFs.create();

      const count = walkAndWrite(fs, root, "/payload", {
        exclude: (path) => path === "skip.txt",
        preserveMode: true,
        preserveSymlinks: true,
      });

      expect(count).toBe(3);
      expect(
        new TextDecoder().decode(fs.readFile("/payload/keep.txt")),
      ).toBe("kept");
      expect(
        new TextDecoder().decode(fs.readFile("/payload/nested/tool")),
      ).toBe("tool");
      expect(fs.stat("/payload/nested").mode & 0o7777).toBe(0o710);
      expect(fs.stat("/payload/nested/tool").mode & 0o7777).toBe(0o751);
      expect(fs.readlink("/payload/alias")).toBe("keep.txt");
      expect(() => fs.lstat("/payload/skip.txt")).toThrow();
    });
  });

  it("rejects an unexcluded symlink unless preservation is requested", () => {
    withSourceTree((root) => {
      const fs = KandeloImageFs.create();

      expect(() => walkAndWrite(fs, root, "/payload")).toThrow(
        new RegExp(
          `VFS image source symlink requires preserveSymlinks or an explicit exclude: ` +
            `${join(root, "alias")}`,
        ),
      );
    });
  });

  it("omits a symlink only through an explicit exclusion", () => {
    withSourceTree((root) => {
      const fs = KandeloImageFs.create();

      const count = walkAndWrite(fs, root, "/payload", {
        exclude: (path) => path === "alias",
      });

      expect(count).toBe(3);
      expect(() => fs.lstat("/payload/alias")).toThrow();
      expect(fs.stat("/payload/nested/tool").mode & 0o7777).toBe(0o644);
    });
  });

  it("propagates a host file read failure", () => {
    withSourceTree((root) => {
      const fs = KandeloImageFs.create();

      expect(() =>
        walkAndWrite(fs, root, "/payload", {
          exclude: (path) => {
            if (path === "alias") return true;
            if (path === "keep.txt") unlinkSync(join(root, path));
            return false;
          },
        })
      ).toThrow();
    });
  });

  it("propagates a host symlink read failure", () => {
    withSourceTree((root) => {
      const fs = KandeloImageFs.create();

      expect(() =>
        walkAndWrite(fs, root, "/payload", {
          preserveSymlinks: true,
          exclude: (path) => {
            if (path === "alias") unlinkSync(join(root, path));
            return false;
          },
        })
      ).toThrow();
    });
  });

  it("propagates a VFS write failure instead of silently omitting the file", () => {
    const root = mkdtempSync(join(tmpdir(), "vfs-walk-error-"));
    try {
      writeFileSync(join(root, "payload.bin"), new Uint8Array([1, 2, 3]));
      const failure = new Error("synthetic VFS write failure");
      const fs = {
        mkdir: vi.fn(),
        open: vi.fn(() => { throw failure; }),
      } as unknown as KandeloImageFs;

      expect(() => walkAndWrite(fs, root, "/payload")).toThrow(failure);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  // No "partial write when the image is full" case: a `KandeloImageFs` has no
  // fixed-size buffer to exhaust. Its memory grows with what is written, and
  // capacity is a DECLARED ceiling recorded in the image and checked by
  // `assertVfsImageCapacity`. That `walkAndWrite` propagates a mid-write
  // failure is "propagates a VFS write failure instead of silently omitting
  // the file", just above.

  it("rejects a source entry type that a VFS image cannot represent", async () => {
    const root = mkdtempSync(join(tmpdir(), "vfs-walk-socket-"));
    const socketPath = join(root, "runtime.sock");
    const server = createServer();
    try {
      await new Promise<void>((resolve, reject) => {
        server.once("error", reject);
        server.listen(socketPath, resolve);
      });
      const fs = KandeloImageFs.create();

      expect(() => walkAndWrite(fs, root, "/payload")).toThrow(
        new RegExp(`Unsupported VFS image source entry: ${socketPath}`),
      );
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("product image capacity", () => {
  it("accepts a container that extends past the filesystem ceiling", () => {
    const capacity = { byteLength: 4097, maxByteLength: 4096 };
    expect(() => assertVfsImageCapacityMetadata(capacity, 4096, "full.vfs")).not.toThrow();
  });
});

describe("SOURCE_DATE_EPOCH", () => {
  it.each([
    [undefined, KANDELO_REFERENCE_EPOCH_SECONDS * 1000],
    ["0", 0],
    ["946684800", 946_684_800_000],
  ])("maps %s to a reproducible millisecond timestamp", (value, expected) => {
    expect(sourceDateEpochMilliseconds(value)).toBe(expected);
  });

  it.each(["-1", "1.5", "01", "NaN", "9007199254741"])(
    "rejects invalid value %s",
    (value) => {
      expect(() => sourceDateEpochMilliseconds(value)).toThrow(
        /SOURCE_DATE_EPOCH/,
      );
    },
  );
});
