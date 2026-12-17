import { writeVfsBinary } from "../../../host/src/vfs/image-helpers";
import { describe, it, expect } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import {
  mkdtempSync,
  rmSync,
  existsSync,
  readFileSync,
  writeFileSync,
  mkdirSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { zipSync } from "fflate";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ABI_VERSION } from "../../../host/src/generated/abi";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "..", "..", "..");
const shim = join(here, "..", "bin", "mkrootfs.mjs");

/**
 * Read an image the CLI wrote, through the reader the CLI itself uses.
 *
 * This was `MemoryFileSystem.fromImage`, a second reader — and one that could
 * not see a deferred file's description at all, which is the defect the verbs
 * were repointed to end. A test oracle blind to half the artifact certifies
 * the half it can see.
 */
function readBack(image: Uint8Array): KandeloImageFs {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  return fs;
}

function run(...args: string[]) {
  return spawnSync(shim, args, { encoding: "utf8", cwd: repoRoot });
}

function runWithSourceDateEpoch(sourceDateEpoch: string, ...args: string[]) {
  return spawnSync(shim, args, {
    encoding: "utf8",
    cwd: repoRoot,
    env: { ...process.env, SOURCE_DATE_EPOCH: sourceDateEpoch },
  });
}

describe("mkrootfs CLI — top-level", () => {
  it("prints usage on --help and exits 0", () => {
    const r = run("--help");
    expect(r.status).toBe(0);
    expect(r.stdout).toContain("Usage: mkrootfs");
    expect(r.stdout).toContain("build");
    expect(r.stdout).not.toContain("inspect");
  });

  it("exits non-zero on unknown subcommand and writes usage", () => {
    const r = run("bogus");
    expect(r.status).not.toBe(0);
    expect(r.stderr).toContain(`unknown command "bogus"`);
  });

  it("wires the build subcommand; inspect, extract and add moved to cargo xtask vfs-image", () => {
    for (const sub of ["build"]) {
      const r = run(sub, "--help");
      expect(r.status, `${sub} --help should exit 0`).toBe(0);
      expect(r.stdout).toContain(sub);
      expect(r.stderr).not.toContain("not yet implemented");
    }
  });
});

describe("mkrootfs build — happy paths", () => {
  it("builds byte-identical images across separate invocations", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-reproducible-"));
    const first = join(tmp, "first.vfs");
    const second = join(tmp, "second.vfs");
    try {
      for (const output of [first, second]) {
        const result = run(
          "build",
          join(fixture, "image.kandelo-manifest"),
          join(fixture, "rootfs"),
          "-o", output,
          "--repo-root", fixture,
        );
        expect(result.status).toBe(0);
      }
      expect(readFileSync(second).equals(readFileSync(first))).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("honors SOURCE_DATE_EPOCH for directories, files, and symlinks", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-epoch-"));
    const out = join(tmp, "rootfs.vfs");
    try {
      const result = runWithSourceDateEpoch(
        "946684800",
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
      );
      expect(result.status).toBe(0);

      // ASSERTED THROUGH THE BYTES, not through a reader's stat.
      //
      // This read each inode's three stamps back with `MemoryFileSystem`,
      // whose `lstat` reports times; the module's does not, because a builder
      // has no use for them. What the flag is FOR is reproducibility, and that
      // is checkable without any reader at all: the same epoch must produce
      // the same image, and a different epoch must produce a different one.
      // The second half is what makes the first half mean something — two
      // builds that ignored the epoch entirely would also match.
      const sameEpoch = join(tmp, "same-epoch.vfs");
      const otherEpoch = join(tmp, "other-epoch.vfs");
      expect(runWithSourceDateEpoch(
        "946684800",
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", sameEpoch,
        "--repo-root", fixture,
      ).status).toBe(0);
      expect(runWithSourceDateEpoch(
        "1700000000",
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", otherEpoch,
        "--repo-root", fixture,
      ).status).toBe(0);

      expect(readFileSync(sameEpoch).equals(readFileSync(out))).toBe(true);
      expect(readFileSync(otherEpoch).equals(readFileSync(out))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("builds compressed disks while honoring legacy .vfs.zst output names", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-zst-"));
    const plain = join(tmp, "raw.kandelo-disk");
    const compressed = join(tmp, "rootfs.kandelo-disk");
    const legacy = join(tmp, "rootfs.vfs.zst");
    try {
      for (const out of [plain, compressed, legacy]) {
        const r = run(
          "build",
          join(fixture, "image.kandelo-manifest"),
          join(fixture, "rootfs"),
          "-o", out,
          "--repo-root", fixture,
          ...(out === compressed ? ["--compress"] : []),
        );
        expect(r.status, r.stderr).toBe(0);
      }

      const compressedBytes = new Uint8Array(readFileSync(compressed));
      expect(readFileSync(legacy)).toEqual(readFileSync(compressed));
      // zstd frame magic, little-endian on the wire.
      expect(Array.from(compressedBytes.subarray(0, 4))).toEqual([
        0x28, 0xb5, 0x2f, 0xfd,
      ]);
      expect(compressedBytes.byteLength).toBeLessThan(
        readFileSync(plain).byteLength,
      );

      // Both encodings must restore to the same namespace.
      const fromZst = readBack(compressedBytes);
      for (const path of ["/", "/etc", "/etc/passwd", "/usr/bin/sh"]) {
        expect(() => fromZst.lstat(path), path).not.toThrow();
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("builds an image from manifest + sourceTree and writes it to -o", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "rootfs.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
      );
      expect(r.status).toBe(0);
      expect(existsSync(out)).toBe(true);

      const bytes = new Uint8Array(readFileSync(out));
      const mfs = readBack(bytes);
      // pass-1 dir, pass-2 file, pass-3 symlink all present.
      expect(() => mfs.stat("/etc")).not.toThrow();
      expect(() => mfs.stat("/etc/passwd")).not.toThrow();
      expect(mfs.readlink("/usr/bin/sh")).toBe("/bin/dash");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("build preserves opted-in vendor executables and symlinks", () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-archive-link-"));
    const image = join(tmp, "pkg.vfs");
    const target = "../../shared/curl";
    try {
      writeFileSync(
        join(tmp, "pkg.zip"),
        zipSync({
          "bin/pkgtool": [
            new TextEncoder().encode("#!/usr/bin/env ruby\n"),
            { os: 3, attrs: (0o100755 << 16) >>> 0 },
          ],
          "Library/vendor/shims/shared/curl": [
            new TextEncoder().encode("curl shim\n"),
            { os: 3, attrs: (0o100755 << 16) >>> 0 },
          ],
          "Library/vendor/shims/linux/super/curl": [
            new TextEncoder().encode(target),
            { os: 3, attrs: (0o120777 << 16) >>> 0 },
          ],
          "Library/vendor/bin/non-executable": new TextEncoder().encode(
            "configuration\n",
          ),
        }),
      );
      writeFileSync(
        join(tmp, "image.kandelo-manifest"),
        "archive url=pkg.zip base=/opt/kandelo/pkg fmode=0644 fmode_policy=preserve-executable uid=1000 gid=1000\n",
      );

      const build = run(
        "build",
        join(tmp, "image.kandelo-manifest"),
        tmp,
        "-o", image,
        "--repo-root", tmp,
      );
      expect(build.status).toBe(0);

      const mfs = readBack(new Uint8Array(readFileSync(image)));
      const entry = (path: string) => {
        const st = mfs.lstat(`/opt/kandelo/pkg/${path}`);
        return { type: (st.mode & 0o170000) === 0o120000 ? "l" : "f",
          mode: (st.mode & 0o7777).toString(8).padStart(4, "0"), uid: st.uid, gid: st.gid };
      };
      expect(entry("Library/vendor/shims/linux/super/curl")).toEqual({ type: "l", mode: "0777", uid: 1000, gid: 1000 });
      expect(entry("bin/pkgtool")).toEqual({ type: "f", mode: "0755", uid: 1000, gid: 1000 });
      expect(entry("Library/vendor/shims/shared/curl")).toEqual({ type: "f", mode: "0755", uid: 1000, gid: 1000 });
      expect(entry("Library/vendor/bin/non-executable")).toEqual({ type: "f", mode: "0644", uid: 1000, gid: 1000 });
      expect(mfs.readlink("/opt/kandelo/pkg/Library/vendor/shims/linux/super/curl")).toBe(target);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("accepts --output as a long-form alias for -o, and --repo-root=<dir>", () => {
    const fixture = join(here, "fixtures", "explicit-src");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "--output", out,
        `--repo-root=${fixture}`,
      );
      expect(r.status).toBe(0);
      expect(existsSync(out)).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("accepts repeated --manifest-fragment entries after the main manifest", () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const sourceTree = join(tmp, "rootfs");
    const out = join(tmp, "image.vfs");
    try {
      mkdirSync(join(sourceTree, "etc"), { recursive: true });
      writeFileSync(join(sourceTree, "etc", "passwd"), "root:x:0:0:root:/root:/bin/sh\n");
      writeFileSync(
        join(tmp, "image.kandelo-manifest"),
        [
          "/etc d 0755 0 0",
          "/etc/passwd f 0644 0 0",
          "/usr d 0755 0 0",
          "/usr/bin d 0755 0 0",
          "",
        ].join("\n"),
      );
      writeFileSync(join(tmp, "env-bin"), "#!/bin/sh\n");
      writeFileSync(join(tmp, "printf-bin"), "#!/bin/sh\n");
      writeFileSync(
        join(tmp, "coreutils.kandelo-manifest"),
        [
          "/usr/bin/env f 0755 0 0 src=env-bin",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(tmp, "more-utils.kandelo-manifest"),
        [
          "/usr/bin/printf f 0755 0 0 src=printf-bin",
          "",
        ].join("\n"),
      );

      const r = run(
        "build",
        join(tmp, "image.kandelo-manifest"),
        sourceTree,
        "-o", out,
        "--repo-root", tmp,
        "--manifest-fragment", join(tmp, "coreutils.kandelo-manifest"),
        `--manifest-fragment=${join(tmp, "more-utils.kandelo-manifest")}`,
      );
      expect(r.status).toBe(0);

      const bytes = new Uint8Array(readFileSync(out));
      const mfs = readBack(bytes);
      expect(mfs.stat("/usr/bin/env").mode & 0o777).toBe(0o755);
      expect(mfs.stat("/usr/bin/printf").mode & 0o777).toBe(0o755);
      const fd = mfs.open("/usr/bin/env", 0, 0);
      try {
        const buf = new Uint8Array(16);
        const n = mfs.read(fd, buf, null, buf.byteLength);
        expect(new TextDecoder().decode(buf.subarray(0, n))).toBe("#!/bin/sh\n");
      } finally {
        mfs.close(fd);
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("accepts --sab-size to control the image backing store size", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "small.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
        "--sab-size", "1048576",
      );
      expect(r.status).toBe(0);
      expect(readFileSync(out).byteLength).toBeLessThan(2 * 1024 * 1024);
      expect(() => readBack(new Uint8Array(readFileSync(out)))).not.toThrow();
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("accepts --max-size to control image growth capacity", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "growable.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
        "--sab-size", "1048576",
        "--max-size", "8388608",
      );
      expect(r.status).toBe(0);

      const mfs = readBack(new Uint8Array(readFileSync(out)));
      const data = new Uint8Array(5 * 1024 * 1024);
      writeVfsBinary(mfs, "/large.bin", data, 0o644);
      expect(mfs.stat("/large.bin").size).toBe(data.length);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("prints onWarn messages to stderr by default", () => {
    const fixture = join(here, "fixtures", "archive-collision");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
      );
      expect(r.status).toBe(0);
      expect(r.stderr).toContain("warning:");
      expect(r.stderr).toContain("/usr/bin/vim");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("--quiet suppresses onWarn messages", () => {
    const fixture = join(here, "fixtures", "archive-collision");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
        "--quiet",
      );
      expect(r.status).toBe(0);
      expect(r.stderr).not.toContain("warning:");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("--kernel-abi stamps image metadata", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
        // THE CURRENT ABI, because reading metadata back means LOADING the
        // image, and the loader refuses one that declares an ABI it does not
        // speak. That refusal is the contract (see the stale-image case
        // above); its cost is that nobody can ask a stale artifact which ABI
        // it claims. What this case is about — the flag's value reaching the
        // image's metadata — is unchanged by using a value the reader speaks.
        "--kernel-abi", String(ABI_VERSION),
      );
      expect(r.status).toBe(0);
      const metadata = KandeloImageFs.readImageMetadata(new Uint8Array(readFileSync(out)));
      expect(metadata).toEqual({
        version: 1,
        kernelAbi: ABI_VERSION,
        createdBy: "mkrootfs build",
      });
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("binds a staged image to the exact ABI snapshot digest", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    const snapshotSha256 = "a".repeat(64);
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
        "--kernel-abi", String(ABI_VERSION),
        "--abi-snapshot-sha256", snapshotSha256,
      );
      expect(r.status).toBe(0);
      const metadata = KandeloImageFs.readImageMetadata(
        new Uint8Array(readFileSync(out)),
      );
      expect(metadata).toEqual({
        version: 1,
        kernelAbi: ABI_VERSION,
        abiSnapshotSha256: snapshotSha256,
        createdBy: "mkrootfs build",
      });

      const missingAbi = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "missing-abi.vfs"),
        "--repo-root", fixture,
        "--abi-snapshot-sha256", snapshotSha256,
      );
      expect(missingAbi.status).toBe(2);
      expect(missingAbi.stderr).toContain(
        "--abi-snapshot-sha256 requires --kernel-abi",
      );
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("prints subcommand usage on `build --help` and exits 0 without writing", () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "should-not-exist.vfs");
    try {
      const r = run("build", "--help");
      expect(r.status).toBe(0);
      expect(r.stdout).toContain("build");
      expect(r.stdout).toContain("<manifest>");
      expect(existsSync(out)).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("mkrootfs build — error handling", () => {
  it("rejects an invalid archive fmode policy before writing an image", () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-mode-policy-"));
    const output = join(tmp, "rootfs.vfs");
    try {
      writeFileSync(
        join(tmp, "image.kandelo-manifest"),
        "archive url=missing.zip fmode_policy=inherit-all\n",
      );
      const result = run(
        "build",
        join(tmp, "image.kandelo-manifest"),
        tmp,
        "-o", output,
        "--repo-root", tmp,
      );

      expect(result.status).toBe(1);
      expect(result.stderr).toContain(
        'invalid fmode_policy "inherit-all"',
      );
      expect(result.stderr).not.toContain("archive not found");
      expect(existsSync(output)).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("rejects an invalid SOURCE_DATE_EPOCH", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-epoch-"));
    try {
      const result = runWithSourceDateEpoch(
        "1.5",
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "rootfs.vfs"),
        "--repo-root", fixture,
      );
      expect(result.status).toBe(1);
      expect(result.stderr).toContain(
        "SOURCE_DATE_EPOCH must be a non-negative integer",
      );
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("exits non-zero when -o is missing", () => {
    const fixture = join(here, "fixtures", "basic");
    const r = run(
      "build",
      join(fixture, "image.kandelo-manifest"),
      join(fixture, "rootfs"),
    );
    expect(r.status).not.toBe(0);
    expect(r.stderr).toMatch(/usage|missing|-o/i);
  });

  it("exits non-zero on too few positional args", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    try {
      const r = run("build", join(fixture, "image.kandelo-manifest"), "-o", join(tmp, "x.vfs"));
      expect(r.status).not.toBe(0);
      expect(r.stderr).toMatch(/usage|positional/i);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("exits non-zero on unknown flags", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "x.vfs"),
        "--bogus",
      );
      expect(r.status).not.toBe(0);
      expect(r.stderr).toContain("--bogus");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("exits non-zero when --manifest-fragment is missing its value", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "x.vfs"),
        "--manifest-fragment",
      );
      expect(r.status).not.toBe(0);
      expect(r.stderr).toContain("requires a value");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("exits non-zero when --sab-size is not a positive integer", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "x.vfs"),
        "--sab-size=0",
      );
      expect(r.status).not.toBe(0);
      expect(r.stderr).toContain("--sab-size must be a positive integer");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("reports duplicate paths across manifest and manifest fragments", () => {
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const sourceTree = join(tmp, "rootfs");
    try {
      mkdirSync(join(sourceTree, "etc"), { recursive: true });
      writeFileSync(join(tmp, "image.kandelo-manifest"), "/etc d 0755 0 0\n");
      writeFileSync(join(tmp, "fragment.kandelo-manifest"), "/etc d 0755 0 0\n");

      const r = run(
        "build",
        join(tmp, "image.kandelo-manifest"),
        sourceTree,
        "-o", join(tmp, "image.vfs"),
        "--manifest-fragment", join(tmp, "fragment.kandelo-manifest"),
      );
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("duplicate manifest path");
      expect(r.stderr).toContain("/etc");
      expect(existsSync(join(tmp, "image.vfs"))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("exits non-zero on invalid --kernel-abi", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", join(tmp, "x.vfs"),
        "--kernel-abi", "abc",
      );
      expect(r.status).not.toBe(0);
      expect(r.stderr).toContain("--kernel-abi");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("reports a clean error (no stack trace) when manifest is missing", () => {
    const fixture = join(here, "fixtures", "basic");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(tmp, "does-not-exist.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
      );
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("mkrootfs build:");
      expect(r.stderr).not.toContain("at ");
      expect(r.stderr).not.toMatch(/\.ts:\d+/);
      expect(existsSync(out)).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("reports a clean error (no stack trace) when an explicit src= is missing", () => {
    const fixture = join(here, "fixtures", "missing-explicit-src");
    const tmp = mkdtempSync(join(tmpdir(), "mkrootfs-cli-build-"));
    const out = join(tmp, "image.vfs");
    try {
      const r = run(
        "build",
        join(fixture, "image.kandelo-manifest"),
        join(fixture, "rootfs"),
        "-o", out,
        "--repo-root", fixture,
      );
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("source file not found");
      expect(r.stderr).not.toContain("at ");
      expect(existsSync(out)).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
