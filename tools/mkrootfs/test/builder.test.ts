import { createHash } from "node:crypto";
import { zstdCompressSync } from "node:zlib";
import { describe, it, expect, beforeAll, vi } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  readFileSync,
  writeFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { zipSync } from "fflate";
import { buildImage } from "../src/builder.ts";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ABI_VERSION } from "../../../host/src/generated/abi";

/**
 * Read an image the builder wrote, through the reader that can see all of it.
 *
 * `MemoryFileSystem.fromImage` stood here as the read-back oracle and could
 * not see a deferred file's description — the builder writes `SDEF`, that
 * reader reads `KLZY` — so for the half of the artifact this file cares most
 * about it reported zero-length ordinary files. An oracle blind to half the
 * artifact certifies the half it can see.
 */
function readBack(image: Uint8Array): KandeloImageFs {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  return fs;
}

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = join(here, "fixtures");
const CENTRAL_DIR_SIGNATURE = 0x02014b50;
const CENTRAL_DIR_FIXED_SIZE = 46;

function readFromImage(mfs: KandeloImageFs, path: string): string {
  return new TextDecoder().decode(mfs.readFile(path));
}

function zipSymlink(
  target: Uint8Array,
): [Uint8Array, { os: number; attrs: number }] {
  return [target, { os: 3, attrs: (0o120777 << 16) >>> 0 }];
}

function zipUnixFile(
  content: string,
  mode: number,
): [Uint8Array, { os: number; attrs: number }] {
  return [
    new TextEncoder().encode(content),
    { os: 3, attrs: ((0o100000 | mode) << 16) >>> 0 },
  ];
}

async function buildArchiveImage(
  entries: Parameters<typeof zipSync>[0],
  archiveFields = "base=/usr fmode=0644 dmode=0755 uid=0 gid=0",
): Promise<Uint8Array> {
  const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-archive-"));
  try {
    writeFileSync(join(tmp, "archive.zip"), zipSync(entries));
    const manifest = join(tmp, "image.kandelo-manifest");
    writeFileSync(manifest, `archive url=archive.zip ${archiveFields}\n`);
    return await buildImage({
      sourceTree: tmp,
      manifest,
      repoRoot: tmp,
    });
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function corruptFirstCentralDirectoryName(zip: Uint8Array): Uint8Array {
  const view = new DataView(zip.buffer, zip.byteOffset, zip.byteLength);
  for (let offset = 0; offset <= zip.byteLength - 4; offset++) {
    if (view.getUint32(offset, true) !== CENTRAL_DIR_SIGNATURE) continue;
    zip[offset + CENTRAL_DIR_FIXED_SIZE] = 0xff;
    return zip;
  }
  throw new Error("central directory entry not found in test ZIP");
}

describe("image builder reproducibility", () => {
  it("produces identical bytes from identical inputs at different wall times", async () => {
    const fixture = join(fixtures, "basic");
    const now = vi.spyOn(Date, "now");

    try {
      now.mockReturnValue(1_700_000_000_000);
      const first = await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
      });

      now.mockReturnValue(1_800_000_000_000);
      const second = await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
      });

      // THE BYTES ARE THE ASSERTION. The per-inode stamps were read back with
      // `MemoryFileSystem`, whose `lstat` reports times; the module's does not,
      // because a builder has nothing to do with them. Byte-identity across two
      // different wall-clock times is the stronger statement anyway — no stamp
      // can be wrong under it — and the clock really did move between the two
      // builds, which is what makes it more than a tautology.
      expect(second.byteLength).toBe(first.byteLength);
      expect(Buffer.from(second).equals(Buffer.from(first))).toBe(true);
    } finally {
      now.mockRestore();
    }
  });

  it("stamps every inode from sourceDateEpochSeconds, and a different epoch shows", async () => {
    // WHAT THE EPOCH DOES, ASSERTED THROUGH THE BYTES. Reading each inode's
    // three stamps needed a reader that reports times; the module's `lstat`
    // does not. What the option is for is a build whose output depends on the
    // declared epoch and on nothing else, and that is two comparisons: the
    // same epoch twice must match, and a different epoch must not — the second
    // is what proves the stamps reached the image at all, since a builder that
    // ignored the option entirely would pass the first.
    const fixture = join(fixtures, "basic");
    const build = (sourceDateEpochSeconds: number) =>
      buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
        sourceDateEpochSeconds,
      });

    const first = await build(946_684_800);
    const again = await build(946_684_800);
    const other = await build(1_700_000_000);

    expect(Buffer.from(again).equals(Buffer.from(first))).toBe(true);
    expect(Buffer.from(other).equals(Buffer.from(first))).toBe(false);
  });

  it.each([-1, 1.5, Number.NaN, 9_007_199_254_741])(
    "rejects invalid sourceDateEpochSeconds %s",
    async (sourceDateEpochSeconds) => {
      const fixture = join(fixtures, "basic");
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
          sourceDateEpochSeconds,
        }),
      ).rejects.toThrow(/sourceDateEpochSeconds must be an integer/);
    },
  );
});

describe("image builder — pass 1: directories", () => {
  it("creates dirs with the manifest's mode/uid/gid", async () => {
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const etc = mfs.stat("/etc");
    expect(etc.mode & 0o777).toBe(0o755);
    expect(etc.uid).toBe(0);
    expect(etc.gid).toBe(0);

    // Sticky-bit dir survives the round-trip.
    const tmp = mfs.stat("/tmp");
    expect(tmp.mode & 0o7777).toBe(0o1777);

    // Non-zero owner.
    const alice = mfs.stat("/home/alice");
    expect(alice.mode & 0o777).toBe(0o700);
    expect(alice.uid).toBe(1000);
    expect(alice.gid).toBe(1000);
  });

  it("orders parents before children regardless of manifest line order", async () => {
    // The basic manifest lists / before /home before /home/alice — already
    // good — but we lean on the depth-sort by relying on /home/alice
    // existing under a parent that is also in the manifest.
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);
    expect(() => mfs.stat("/home/alice")).not.toThrow();
  });
});

describe("image builder — pass 2: regular files", () => {
  it("reads files from sourceTree using implicit src", async () => {
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const passwd = mfs.stat("/etc/passwd");
    expect(passwd.mode & 0o777).toBe(0o644);
    expect(passwd.uid).toBe(0);
    expect(passwd.gid).toBe(0);

    const text = readFromImage(mfs, "/etc/passwd");
    expect(text).toContain("root:x:0:0");
    expect(text).toContain("daemon:x:1:1");
    expect(text).toContain("nobody:x:65534:65534");
  });

  it("resolves explicit src= relative to repoRoot, bypassing sourceTree", async () => {
    const fixture = join(fixtures, "explicit-src");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const st = mfs.stat("/etc/mytool.conf");
    expect(st.mode & 0o777).toBe(0o644);
    expect(readFromImage(mfs, "/etc/mytool.conf")).toBe("some config\n");
  });

  it("registers lazy file entries without embedding their content", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-lazy-"));
    try {
      const manifest = join(tmp, "image.kandelo-manifest");
      writeFileSync(
        manifest,
        [
          "/usr d 0755 0 0",
          "/usr/bin d 0755 0 0",
          "/usr/bin/find f 0755 0 0 lazy_url=binaries/programs/wasm32/findutils/find.wasm lazy_size=12345"
            + " lazy_sha256=" + "a".repeat(64),
          "",
        ].join("\n"),
      );
      const image = await buildImage({
        sourceTree: tmp,
        manifest,
        repoRoot: tmp,
      });
      // Read back with the writer's OWN reader. `MemoryFileSystem` cannot
      // read this image: it understands `KLZY` and the builder now emits
      // `SDEF`, so it would report the deferred file as a zero-length ordinary
      // one — an image full of deferred files loading as an image with none,
      // which is exactly the failure the format change exists to prevent. A
      // test that kept the old reader would have asserted that failure.
      const reader = KandeloImageFs.create();
      reader.loadImage(image);

      const st = reader.stat("/usr/bin/find");
      expect(st.mode & 0o777).toBe(0o755);
      // The REAL length, from the deferred record, not the zero-length stub
      // the body carries.
      expect(st.size).toBe(12345);
      expect(st.deferred).toBe(true);

      const { files } = reader.lazyEntries();
      expect(files).toHaveLength(1);
      expect(files[0].path).toBe("/usr/bin/find");
      expect(files[0].size).toBe(12345);
      expect(files[0].archiveId).toBe(0);
      // Addressed by its own URI, because nothing else says where its bytes
      // are. This is the field the kernel relays; the descriptor beside it
      // stays opaque.
      expect(files[0].uri).toBe("binaries/programs/wasm32/findutils/find.wasm");
      // And the digest, which is what the kernel checks the fetched bytes
      // against. Without this assertion the builder could drop it on the way to
      // the writer and every test would still pass — which is how a lazy
      // setuid binary ends up fetched with its length as the only check.
      expect(Array.from(files[0].digest, (b) => b.toString(16).padStart(2, "0")).join(""))
        .toBe("a".repeat(64));
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("image builder — pass 3: symlinks", () => {
  it("creates symlinks with the manifest's target and owner", async () => {
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const link = mfs.lstat("/usr/bin/sh");
    // Symlink mode bits: just confirm it's reported as a symlink (S_IFLNK = 0o120000).
    expect((link.mode & 0o170000) >>> 0).toBe(0o120000);
    expect(link.uid).toBe(0);
    expect(link.gid).toBe(0);

    const target = mfs.readlink("/usr/bin/sh");
    expect(target).toBe("/bin/dash");
  });
});

describe("image builder — pass 4: archives", () => {
  const fixture = join(fixtures, "archive");
  const zipPath = join(fixture, "opt", "vim-mini.zip");

  beforeAll(() => {
    mkdirSync(join(fixture, "opt"), { recursive: true });
    const zipBytes = zipSync({
      "bin/vim": new TextEncoder().encode("#!fake-vim\n"),
      "bin/vi": [
        new TextEncoder().encode("vim"),
        { os: 3, attrs: (0o120777 << 16) >>> 0 },
      ],
      "share/vim/vim91/vimrc": new TextEncoder().encode("set nu\n"),
    });
    writeFileSync(zipPath, zipBytes);
  });

  it("extracts archive members under base= with per-archive fmode/dmode/owner", async () => {
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const vim = mfs.stat("/usr/bin/vim");
    expect(vim.mode & 0o777).toBe(0o644); // archive's fmode wins
    expect(vim.uid).toBe(0);
    expect(vim.gid).toBe(0);
    expect(readFromImage(mfs, "/usr/bin/vim")).toBe("#!fake-vim\n");

    const vimrc = mfs.stat("/usr/share/vim/vim91/vimrc");
    expect(vimrc.mode & 0o777).toBe(0o644);
    expect(readFromImage(mfs, "/usr/share/vim/vim91/vimrc")).toBe("set nu\n");
  });

  it("keeps fixed fmode semantics for Unix executable entries by default", async () => {
    const image = await buildArchiveImage({
      "bin/tool": zipUnixFile("#!/bin/sh\n", 0o755),
    });
    const mfs = readBack(image);

    expect(mfs.stat("/usr/bin/tool").mode & 0o777).toBe(0o644);
  });

  it("preserves only trusted Unix executable bits when explicitly requested", async () => {
    const target = new TextEncoder().encode("../../shared/curl");
    const image = await buildArchiveImage(
      {
        "bin/pkgtool": zipUnixFile("#!/usr/bin/env ruby\n", 0o755),
        "Library/vendor/shims/shared/curl": zipUnixFile(
          "#!/bin/sh\nexec /usr/bin/curl \"$@\"\n",
          0o4755,
        ),
        "Library/vendor/shims/shared/group-tool": zipUnixFile(
          "#!/bin/sh\n",
          0o710,
        ),
        "Library/vendor/shims/linux/super/curl": zipSymlink(target),
        "Library/vendor/bin/non-executable": new TextEncoder().encode(
          "configuration\n",
        ),
        "Library/vendor/readme.txt": zipUnixFile("read me\n", 0o600),
      },
      "base=/opt/kandelo/pkg fmode=0644 fmode_policy=preserve-executable dmode=0755 uid=1000 gid=1000",
    );
    const mfs = readBack(image);
    const prefix = "/opt/kandelo/pkg";

    expect(mfs.stat(`${prefix}/bin/pkgtool`).mode & 0o7777).toBe(0o755);
    expect(
      mfs.stat(`${prefix}/Library/vendor/shims/shared/curl`).mode & 0o7777,
    ).toBe(0o755);
    expect(
      mfs.stat(`${prefix}/Library/vendor/shims/shared/group-tool`).mode &
        0o7777,
    ).toBe(0o754);

    // set-ID and archive read/write bits are not imported. Non-Unix entries
    // also stay at fmode even when their path triggers ZipEntry's executable
    // compatibility default.
    expect(
      mfs.stat(`${prefix}/Library/vendor/bin/non-executable`).mode & 0o7777,
    ).toBe(0o644);
    expect(
      mfs.stat(`${prefix}/Library/vendor/readme.txt`).mode & 0o7777,
    ).toBe(0o644);

    const linkPath = `${prefix}/Library/vendor/shims/linux/super/curl`;
    expect(mfs.readlink(linkPath)).toBe("../../shared/curl");
    expect(readFromImage(mfs, linkPath)).toContain("exec /usr/bin/curl");
    expect(mfs.stat(linkPath).uid).toBe(1000);
    expect(mfs.stat(linkPath).gid).toBe(1000);
  });

  it("creates parent dirs on demand using dmode", async () => {
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    // /usr/bin is NOT in the manifest — the archive must create it.
    const usrBin = mfs.stat("/usr/bin");
    expect(usrBin.mode & 0o777).toBe(0o755); // archive's dmode

    // /usr/share IS in the manifest (mode 0755) — pass 1 already created it.
    // The archive must not clobber/recreate it.
    const usrShare = mfs.stat("/usr/share");
    expect(usrShare.mode & 0o777).toBe(0o755);
  });

  it("preserves Unix symlinks from archive metadata", async () => {
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    const vi = mfs.lstat("/usr/bin/vi");
    expect((vi.mode & 0o170000) >>> 0).toBe(0o120000);
    expect(vi.uid).toBe(0);
    expect(vi.gid).toBe(0);
    expect(mfs.readlink("/usr/bin/vi")).toBe("vim");
  });

  it("preserves parent-relative symlink targets byte-for-byte", async () => {
    const targetBytes = new TextEncoder().encode("../../shared/curl");
    const image = await buildArchiveImage(
      {
        "Library/vendor/shims/shared/curl": new TextEncoder().encode(
          "#!/bin/sh\nexec /usr/bin/curl \"$@\"\n",
        ),
        "Library/vendor/shims/linux/super/curl": zipSymlink(targetBytes),
      },
      "base=/opt/kandelo/pkg fmode=0640 dmode=0750 uid=1000 gid=1000",
    );
    const mfs = readBack(image);
    const linkPath =
      "/opt/kandelo/pkg/Library/vendor/shims/linux/super/curl";

    const link = mfs.lstat(linkPath);
    expect((link.mode & 0o170000) >>> 0).toBe(0o120000);
    expect(link.mode & 0o777).toBe(0o777);
    expect(link.uid).toBe(1000);
    expect(link.gid).toBe(1000);
    expect(mfs.readlink(linkPath)).toBe("../../shared/curl");
    expect(new TextEncoder().encode(mfs.readlink(linkPath))).toEqual(
      targetBytes,
    );

    // Following the relative target reaches the ordinary archive file.
    expect(readFromImage(mfs, linkPath)).toContain("exec /usr/bin/curl");
    const target = mfs.stat(
      "/opt/kandelo/pkg/Library/vendor/shims/shared/curl",
    );
    expect(target.mode & 0o777).toBe(0o640);
    expect(target.uid).toBe(1000);
    expect(target.gid).toBe(1000);
    const parent = mfs.stat(
      "/opt/kandelo/pkg/Library/vendor/shims/linux/super",
    );
    expect(parent.mode & 0o777).toBe(0o750);
    expect(parent.uid).toBe(1000);
    expect(parent.gid).toBe(1000);
  });
});

describe("image builder — validation", () => {
  describe("missing source files", () => {
    it("errors on missing implicit source with manifest line number and resolved path", async () => {
      const fixture = join(fixtures, "missing-source");
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(/line 3.*source file not found.*rootfs\/etc\/passwd/);
    });

    it("errors on missing explicit src= with manifest line number", async () => {
      const fixture = join(fixtures, "missing-explicit-src");
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(/line 3.*source file not found.*missing\/foo\.cfg/);
    });
  });

  describe("duplicate manifest paths", () => {
    it("errors on two entries declaring the same path with both line numbers", async () => {
      const fixture = join(fixtures, "dup-paths");
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(/duplicate.*\/etc\/passwd.*line 3.*line 4/);
    });
  });

  describe("canonical manifest paths", () => {
    it.each([
      ["repeated slash", "/usr/bin//tool"],
      ["dot component", "/usr/./bin"],
      ["parent component", "/usr/lib/../bin"],
      ["leading double slash", "//usr/bin"],
    ])("rejects a %s before creating a VFS", async (_label, path) => {
      const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-manifest-path-"));
      // SPIED ON THE CLASS THE BUILDER ACTUALLY USES, since 2026-09-17.
      // This watched `MemoryFileSystem.create`, which `buildImage` stopped
      // calling when it repointed at the module — so "no VFS was created
      // before the error" was true of a constructor nobody was going to call
      // either way, and the assertion could not fail.
      const create = vi.spyOn(KandeloImageFs, "create");
      try {
        const manifest = join(tmp, "image.kandelo-manifest");
        writeFileSync(manifest, `${path} d 0755 0 0\n`);

        await expect(
          buildImage({ sourceTree: tmp, manifest, repoRoot: tmp }),
        ).rejects.toThrow(/is not a canonical absolute POSIX path/);
        expect(create).not.toHaveBeenCalled();
      } finally {
        create.mockRestore();
        rmSync(tmp, { recursive: true, force: true });
      }
    });

    it("rejects a raw-path duplicate that aliases an earlier manifest path", async () => {
      const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-manifest-alias-"));
      try {
        const manifest = join(tmp, "image.kandelo-manifest");
        writeFileSync(
          manifest,
          [
            "/usr/bin/tool d 0755 0 0",
            "/usr/bin//tool d 0755 0 0",
            "",
          ].join("\n"),
        );

        await expect(
          buildImage({ sourceTree: tmp, manifest, repoRoot: tmp }),
        ).rejects.toThrow(/manifest path "\/usr\/bin\/\/tool".*not a canonical/);
      } finally {
        rmSync(tmp, { recursive: true, force: true });
      }
    });

    it("rejects an aliased explicit-source override before archive extraction", async () => {
      const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-override-alias-"));
      // SPIED ON THE CLASS THE BUILDER ACTUALLY USES, since 2026-09-17.
      // This watched `MemoryFileSystem.create`, which `buildImage` stopped
      // calling when it repointed at the module — so "no VFS was created
      // before the error" was true of a constructor nobody was going to call
      // either way, and the assertion could not fail.
      const create = vi.spyOn(KandeloImageFs, "create");
      try {
        writeFileSync(join(tmp, "override"), "explicit\n");
        writeFileSync(
          join(tmp, "archive.zip"),
          zipSync({ "bin/tool": new TextEncoder().encode("archive\n") }),
        );
        const manifest = join(tmp, "image.kandelo-manifest");
        writeFileSync(
          manifest,
          [
            "/usr d 0755 0 0",
            "/usr/bin d 0755 0 0",
            "/usr/bin//tool f 0755 0 0 src=override",
            "archive url=archive.zip base=/usr",
            "",
          ].join("\n"),
        );

        await expect(
          buildImage({ sourceTree: tmp, manifest, repoRoot: tmp }),
        ).rejects.toThrow(/manifest path "\/usr\/bin\/\/tool".*not a canonical/);
        expect(create).not.toHaveBeenCalled();
      } finally {
        create.mockRestore();
        rmSync(tmp, { recursive: true, force: true });
      }
    });

    it("blocks a manifest symlink alias from redirecting an archive write", async () => {
      const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-symlink-alias-"));
      // SPIED ON THE CLASS THE BUILDER ACTUALLY USES, since 2026-09-17.
      // This watched `MemoryFileSystem.create`, which `buildImage` stopped
      // calling when it repointed at the module — so "no VFS was created
      // before the error" was true of a constructor nobody was going to call
      // either way, and the assertion could not fail.
      const create = vi.spyOn(KandeloImageFs, "create");
      try {
        writeFileSync(join(tmp, "passwd"), "root:x:0:0:root:/root:/bin/sh\n");
        writeFileSync(
          join(tmp, "archive.zip"),
          zipSync({ "bin/tool": new TextEncoder().encode("overwritten\n") }),
        );
        const manifest = join(tmp, "image.kandelo-manifest");
        writeFileSync(
          manifest,
          [
            "/etc d 0755 0 0",
            "/etc/passwd f 0600 42 43 src=passwd",
            "/usr d 0755 0 0",
            "/usr/bin d 0755 0 0",
            "/usr/bin//tool l 0777 1000 1000 target=/etc/passwd",
            "archive url=archive.zip base=/usr fmode=0666 uid=2000 gid=2000",
            "",
          ].join("\n"),
        );

        await expect(
          buildImage({ sourceTree: tmp, manifest, repoRoot: tmp }),
        ).rejects.toThrow(/manifest path "\/usr\/bin\/\/tool".*not a canonical/);
        expect(create).not.toHaveBeenCalled();
        expect(readFileSync(join(tmp, "passwd"), "utf8")).toBe(
          "root:x:0:0:root:/root:/bin/sh\n",
        );
      } finally {
        create.mockRestore();
        rmSync(tmp, { recursive: true, force: true });
      }
    });
  });

  describe("missing archive url=", () => {
    it("errors with manifest line number and url path", async () => {
      const fixture = join(fixtures, "missing-archive-url");
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(/line 3.*archive not found.*opt\/missing\.zip/);
    });
  });

  describe("archive member paths", () => {
    it.each([
      ["absolute POSIX path", "/etc/passwd", /must be relative, not absolute/],
      [
        "absolute drive path",
        "C:/Windows/system.ini",
        /must be relative, not absolute/,
      ],
      ["backslash separator", "bin\\tool", /contains a backslash/],
      [
        "escaping parent component",
        "../outside",
        /not a canonical relative path/,
      ],
      [
        "embedded parent component",
        "bin/../outside",
        /not a canonical relative path/,
      ],
      ["dot component", "bin/./tool", /not a canonical relative path/],
      ["empty component", "bin//tool", /not a canonical relative path/],
      ["NUL byte", "bin/tool\0hidden", /contains a NUL byte/],
    ])("rejects a %s", async (_label, memberName, expected) => {
      await expect(
        buildArchiveImage({
          [memberName as string]: new TextEncoder().encode("malicious\n"),
        }),
      ).rejects.toThrow(expected as RegExp);
    });

    it.each(["/usr/../etc", "/usr//", "//usr"])(
      "rejects non-canonical archive base %s before mounting members",
      async (base) => {
        await expect(
          buildArchiveImage(
            { "bin/tool": new TextEncoder().encode("tool\n") },
            `base=${base}`,
          ),
        ).rejects.toThrow(
          /archive .* base .* is not a canonical absolute POSIX path/,
        );
      },
    );

    it("rejects invalid central-directory UTF-8 before creating a VFS", async () => {
      const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-invalid-name-"));
      // SPIED ON THE CLASS THE BUILDER ACTUALLY USES, since 2026-09-17.
      // This watched `MemoryFileSystem.create`, which `buildImage` stopped
      // calling when it repointed at the module — so "no VFS was created
      // before the error" was true of a constructor nobody was going to call
      // either way, and the assertion could not fail.
      const create = vi.spyOn(KandeloImageFs, "create");
      try {
        writeFileSync(
          join(tmp, "archive.zip"),
          corruptFirstCentralDirectoryName(
            zipSync({ tool: new TextEncoder().encode("content\n") }),
          ),
        );
        const manifest = join(tmp, "image.kandelo-manifest");
        writeFileSync(manifest, "archive url=archive.zip base=/usr\n");

        await expect(
          buildImage({ sourceTree: tmp, manifest, repoRoot: tmp }),
        ).rejects.toThrow(/Invalid UTF-8 in ZIP member name/);
        expect(create).not.toHaveBeenCalled();
      } finally {
        create.mockRestore();
        rmSync(tmp, { recursive: true, force: true });
      }
    });
  });

  describe("archive symlink targets", () => {
    it.each([
      ["empty", new Uint8Array(0), /has an empty target/],
      [
        "NUL-containing",
        new Uint8Array([0x2e, 0x2f, 0x00, 0x78]),
        /contains a NUL byte/,
      ],
      ["invalid UTF-8", new Uint8Array([0xc3, 0x28]), /not valid UTF-8/],
    ])("rejects a %s target", async (_label, target, expected) => {
      await expect(
        buildArchiveImage({
          "bin/tool": zipSymlink(target as Uint8Array),
        }),
      ).rejects.toThrow(expected as RegExp);
    });
  });

  describe("archive path types", () => {
    it("rejects a file and directory claiming the same VFS path", async () => {
      await expect(
        buildArchiveImage({
          "share/tool": new TextEncoder().encode("file\n"),
          "share/tool/": new Uint8Array(0),
        }),
      ).rejects.toThrow(/archive type collision at "\/usr\/share\/tool"/);
    });

    it("rejects descendants below an archive symlink", async () => {
      await expect(
        buildArchiveImage({
          "bin/tool": zipSymlink(new TextEncoder().encode("../shared/tool")),
          "bin/tool/plugin": new TextEncoder().encode("must not escape\n"),
        }),
      ).rejects.toThrow(
        /archive member "\/usr\/bin\/tool\/plugin".*descends through archive symlink "\/usr\/bin\/tool"/,
      );
    });
  });

  describe("archive-vs-archive collisions", () => {
    const fixture = join(fixtures, "archive-archive-collision");
    const optDir = join(fixture, "opt");

    beforeAll(() => {
      mkdirSync(optDir, { recursive: true });
      writeFileSync(
        join(optDir, "a.zip"),
        zipSync({ "share/foo": new TextEncoder().encode("from a\n") }),
      );
      writeFileSync(
        join(optDir, "b.zip"),
        zipSync({ "share/foo": new TextEncoder().encode("from b\n") }),
      );
    });

    it("errors when two archives both ship the same path", async () => {
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(
        /archive collision at "\/usr\/share\/foo".*opt\/a\.zip.*line 4.*opt\/b\.zip.*line 5/,
      );
    });
  });

  describe("explicit-vs-archive overrides", () => {
    const fixture = join(fixtures, "archive-collision");
    const zipPath = join(fixture, "opt", "vim-mini.zip");

    beforeAll(() => {
      mkdirSync(join(fixture, "opt"), { recursive: true });
      writeFileSync(
        zipPath,
        zipSync({
          "bin/vim": new TextEncoder().encode("#!archive-vim\n"),
          "bin/other": new TextEncoder().encode("from archive\n"),
        }),
      );
    });

    it("explicit src= entry wins over archive-provided same path", async () => {
      const image = await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
      });
      const mfs = readBack(image);

      const vim = mfs.stat("/usr/bin/vim");
      expect(vim.mode & 0o777).toBe(0o755); // explicit entry's mode (not archive's 0644)
      expect(readFromImage(mfs, "/usr/bin/vim")).toBe("#!override-vim\n");
    });

    it("non-overlapping archive entries still extract alongside the override", async () => {
      const image = await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
      });
      const mfs = readBack(image);
      expect(readFromImage(mfs, "/usr/bin/other")).toBe("from archive\n");
    });

    it("reports the override via onWarn callback so users can audit", async () => {
      const warnings: string[] = [];
      await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
        onWarn: (msg) => warnings.push(msg),
      });
      expect(warnings).toHaveLength(1);
      expect(warnings[0]).toMatch(
        /\/usr\/bin\/vim.*manifest line 4.*overrides.*opt\/vim-mini\.zip/,
      );
    });
  });

  describe("implicit-vs-archive collisions are rejected", () => {
    const fixture = join(fixtures, "archive-implicit-collision");
    const zipPath = join(fixture, "opt", "vim-mini.zip");

    beforeAll(() => {
      mkdirSync(join(fixture, "opt"), { recursive: true });
      writeFileSync(
        zipPath,
        zipSync({ "bin/vim": new TextEncoder().encode("#!archive-vim\n") }),
      );
    });

    it("errors when an implicit f-entry (no src=) overlaps an archive path", async () => {
      await expect(
        buildImage({
          sourceTree: join(fixture, "rootfs"),
          manifest: join(fixture, "image.kandelo-manifest"),
          repoRoot: fixture,
        }),
      ).rejects.toThrow(
        /\/usr\/bin\/vim.*implicit file.*line 4.*shipped by archive.*opt\/vim-mini\.zip.*line 6.*add src=/,
      );
    });
  });

  describe("explicit dir + archive at same path", () => {
    // Documented behavior from Task 2.4: archive does NOT clobber an explicit
    // dir's mode/uid/gid; the manifest dir wins. Validation should not break this.
    it("preserves the explicit dir's mode when archive entries land underneath", async () => {
      const fixture = join(fixtures, "archive");
      const image = await buildImage({
        sourceTree: join(fixture, "rootfs"),
        manifest: join(fixture, "image.kandelo-manifest"),
        repoRoot: fixture,
      });
      const mfs = readBack(image);
      const usrShare = mfs.stat("/usr/share");
      expect(usrShare.mode & 0o777).toBe(0o755);
    });
  });
});

describe("image builder — round-trip", () => {
  it("grows past the initial backing store without truncating source files", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-growth-"));
    try {
      const source = new Uint8Array(2 * 1024 * 1024);
      for (let i = 0; i < source.byteLength; i++) source[i] = i & 0xff;
      writeFileSync(join(tmp, "large.bin"), source);
      const manifest = join(tmp, "image.kandelo-manifest");
      writeFileSync(
        manifest,
        "/ d 0755 0 0\n/large.bin f 0644 0 0 src=large.bin\n",
      );

      const image = await buildImage({
        sourceTree: tmp,
        manifest,
        repoRoot: tmp,
        sabSize: 1024 * 1024,
        maxSizeBytes: 4 * 1024 * 1024,
      });
      const restored = readBack(image);
      const stat = restored.stat("/large.bin");
      expect(stat.size).toBe(source.byteLength);

      const actual = new Uint8Array(source.byteLength);
      const fd = restored.open("/large.bin", 0, 0);
      try {
        let offset = 0;
        while (offset < actual.byteLength) {
          const count = restored.read(
            fd,
            actual.subarray(offset),
            null,
            actual.byteLength - offset,
          );
          expect(count).toBeGreaterThan(0);
          offset += count;
        }
      } finally {
        restored.close(fd);
      }
      expect(Buffer.from(actual).equals(Buffer.from(source))).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  // RETIRED 2026-09-17 with `sdef-reader-guard.ts`, three cases: the refusal,
  // and its two controls.
  //
  // The guard existed because `mkrootfs`'s CLI read images with
  // `MemoryFileSystem` — which reads `KLZY` — while its own builder writes
  // `SDEF`. A blind reader finds no deferred files and reports each as a
  // zero-length ordinary file, so `inspect` would print that, `extract` would
  // write it to disk, and `add` would SAVE IT BACK, turning a rootfs full of
  // lazy binaries into an image with none. Refusing was the honest answer
  // available at the time.
  //
  // Its own docstring named the fix and why it was blocked: the verbs could
  // not read with `KandeloImageFs` because "the seal verification they perform
  // has no module entry point, and adding one breaches
  // `kandeloImageModuleEntryPoints`". That is no longer true, and no entry
  // point was added — `rootfs::load_image` authenticates cohort seals itself,
  // so `loadImage` verifies through the door that already existed.
  //
  // All three verbs read with the module now, so there is no second reader to
  // disagree with and nothing left to refuse. A guard that cannot fire is a
  // second place for a rule to live; this one is deleted rather than kept as
  // reassurance.

  it("stamps the declared capacity into the image it emits", async () => {
    // The capacity is a PROMISE carried by the artifact — consumers size
    // buffers and judge headroom from it — so it has to arrive there, not just
    // be passed to the builder. Nothing checked that until a mutant deleted
    // the call that sets it and every test stayed green.
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-capacity-"));
    try {
      const manifest = join(tmp, "image.kandelo-manifest");
      writeFileSync(manifest, "/ d 0755 0 0\n/small.txt f 0644 0 0 src=small.txt\n");
      writeFileSync(join(tmp, "small.txt"), "hi");
      // Above the default 16 MiB `sabSize`, which is still the floor the
      // builder validates a declared capacity against.
      const declared = 64 * 1024 * 1024;
      const image = await buildImage({
        sourceTree: tmp,
        manifest,
        repoRoot: tmp,
        maxSizeBytes: declared,
      });

      const reader = KandeloImageFs.create();
      reader.loadImage(image);
      expect(reader.exportCapacityBytes()).toBe(declared);
      // And it is a FLOOR on growth, not a description of the artifact: the
      // image itself is far smaller than what it declares room for.
      expect(image.byteLength).toBeLessThan(declared);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("refuses an image that does not fit the capacity it declares", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-builder-enospc-"));
    try {
      const source = new Uint8Array(2 * 1024 * 1024);
      writeFileSync(join(tmp, "large.bin"), source);
      const manifest = join(tmp, "image.kandelo-manifest");
      writeFileSync(
        manifest,
        "/ d 0755 0 0\n/large.bin f 0644 0 0 src=large.bin\n",
      );

      await expect(
        buildImage({
          sourceTree: tmp,
          manifest,
          repoRoot: tmp,
          sabSize: 1024 * 1024,
          maxSizeBytes: 1024 * 1024,
        }),
        // The refusal changed SHAPE with the writer, and deliberately.
        //
        // It used to be a short write: the memfs backing store was a
        // SharedArrayBuffer of exactly `maxSizeBytes`, so an oversized tree ran
        // out of buffer mid-file and the builder caught the truncation. That
        // was a real guarantee resting on an allocation accident — it held only
        // while the writer happened to allocate, and the Rust writer plans and
        // streams instead, so nothing runs out.
        //
        // Stated directly now: an image whose declared growth ceiling is below
        // its own emitted size declares a ceiling under its floor, and every
        // consumer sizing a buffer from that declaration is wrong. Same
        // manifest, same refusal, a reason that does not depend on how the
        // writer gets its memory.
      ).rejects.toThrow(
        /does not fit its declared capacity: [0-9]+ bytes emitted, 1048576 declared/,
      );
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("save → load preserves a multi-pass image end-to-end", async () => {
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
    });
    const mfs = readBack(image);

    // Dirs from pass 1
    expect(() => mfs.stat("/etc")).not.toThrow();
    expect(() => mfs.stat("/tmp")).not.toThrow();
    expect(() => mfs.stat("/home/alice")).not.toThrow();
    // File from pass 2
    expect(() => mfs.stat("/etc/passwd")).not.toThrow();
    // Symlink from pass 3
    expect(mfs.readlink("/usr/bin/sh")).toBe("/bin/dash");
  });

  it("can stamp image-level kernel ABI metadata", async () => {
    const fixture = join(fixtures, "basic");
    const image = await buildImage({
      sourceTree: join(fixture, "rootfs"),
      manifest: join(fixture, "image.kandelo-manifest"),
      repoRoot: fixture,
      metadata: {
        version: 1,
        // THE CURRENT ABI, because both reads below LOAD the image and the
        // loader refuses one declaring an ABI it does not speak. That refusal
        // is the contract; its cost is that no reader can report what a stale
        // artifact claims. The claim here — that declared metadata reaches the
        // image and comes back — needs a value the reader speaks.
        kernelAbi: ABI_VERSION,
        createdBy: "builder.test",
      },
    });

    expect(KandeloImageFs.readImageMetadata(image)).toEqual({
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy: "builder.test",
    });
    expect(readBack(image).getImageMetadata()).toEqual({
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy: "builder.test",
    });
  });
});

describe("lazy manifest fragments", () => {
  async function buildWithFragment(fragment: string, base = "/usr d 0755\n") {
    const dir = mkdtempSync(join(tmpdir(), "mkrootfs-lazy-fragment-"));
    try {
      const manifest = join(dir, "base.kandelo-manifest");
      const extra = join(dir, "tools.kandelo-manifest");
      writeFileSync(manifest, base);
      writeFileSync(extra, fragment);
      const zip = zipSync({ "bin/tool": zipUnixFile("tool", 0o755), "share/data": zipUnixFile("data", 0o644) });
      writeFileSync(join(dir, "tool.zip"), zip);
      writeFileSync(join(dir, "links.zip"), zipSync({ "bin/alias": zipSymlink(new TextEncoder().encode("tool")) }));
      writeFileSync(join(dir, "dirs.zip"), zipSync({ "share/": new Uint8Array() }));
      writeFileSync(join(dir, "program.wasm"), "program");
      writeFileSync(join(dir, "program.zst"), zstdCompressSync("program"));
      const image = await buildImage({
        manifest, manifestFragments: [extra], sourceTree: dir, repoRoot: dir,
      });
      return { fs: readBack(image), zip };
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  const archive = "lazy-archive url=kandelo-lazy:tool.zip base=/usr";

  it("records integrity, mode, ownership and every member", async () => {
    const { fs, zip } = await buildWithFragment(archive + " fmode=0750 dmode=0751 uid=3 gid=4");
    for (const path of ["/usr/bin/tool", "/usr/share/data"]) {
      expect(fs.lstat(path)).toMatchObject({ deferred: true, mode: 0o100750, uid: 3, gid: 4 });
    }
    expect(fs.lstat("/usr/bin")).toMatchObject({ mode: 0o40751, uid: 3, gid: 4 });
    expect(fs.lazyEntries().archives).toMatchObject([{
      uri: "kandelo-lazy:tool.zip", bytes: zip.length, digest: new Uint8Array(createHash("sha256").update(zip).digest()),
    }]);
  });

  it("materializes eager artifacts and hashes lazy artifacts from the same inputs", async () => {
    const { fs } = await buildWithFragment(
      "/usr/lazy f 0755 artifact=program.wasm lazy_url=kandelo-lazy:program.wasm\n" +
      "/usr/eager f 0755 artifact=program.wasm\n/usr/alias l 0777 target=/usr/lazy",
    );
    expect(fs.lstat("/usr/lazy")).toMatchObject({ deferred: true, size: 7 });
    expect(fs.readlink("/usr/alias")).toBe("/usr/lazy");
    expect(readFromImage(fs, "/usr/eager")).toBe("program");
  });

  it("registers standalone compressed files as deferred members", async () => {
    const { fs } = await buildWithFragment(
      "lazy-archive url=kandelo-lazy:program.zst base=/usr member=program format=zstd",
    );
    expect(fs.lstat("/usr/program")).toMatchObject({ deferred: true, size: 7, mode: 0o100755 });
  });

  it("installs an archive that holds only symlinks", async () => {
    const { fs } = await buildWithFragment(
      archive + "\nlazy-archive url=kandelo-lazy:links.zip base=/usr",
    );
    expect(fs.readlink("/usr/bin/alias")).toBe("tool");
    expect(fs.lstat("/usr/bin/tool")).toMatchObject({ deferred: true });
  });

  it("refuses an archive that holds only directories", async () => {
    await expect(buildWithFragment("lazy-archive url=kandelo-lazy:dirs.zip base=/usr"))
      .rejects.toThrow(/contains no files or symlinks/);
  });

  it("rejects lazy archive collisions across fragments", async () => {
    await expect(buildWithFragment(archive, "/usr d 0755\n/usr/bin/tool f 0755 src=program.wasm"))
      .rejects.toThrow(/collision.*\/usr\/bin\/tool/);
    await expect(buildWithFragment(archive, "archive url=tool.zip base=/usr"))
      .rejects.toThrow(/archive collision/);
    await expect(buildWithFragment(archive, "/usr/bin l 0777 target=/opt"))
      .rejects.toThrow(/descends through manifest symlink/);
  });

  it("cites both fragments for duplicate node declarations", async () => {
    await expect(buildWithFragment("/usr d 0755"))
      .rejects.toThrow(/base\.kandelo-manifest line 1 and .*tools\.kandelo-manifest line 1/);
  });
});
