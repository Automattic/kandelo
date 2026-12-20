import { afterEach, describe, it, expect } from "vitest";
import {
  chmodSync,
  lstatSync,
  mkdtempSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  modeAfterRegularFileMutation,
  NativeMetadataOverlay,
  pathAccess,
  stampNativeStatusChange,
  synthesizePosixMode,
} from "../../src/platform/native-metadata";

const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;
const S_IFLNK = 0o120000;
const roots: string[] = [];

afterEach(() => {
  while (roots.length > 0) {
    rmSync(roots.pop()!, { recursive: true, force: true });
  }
});

describe("modeAfterRegularFileMutation", () => {
  it.each(["content", "ownership"] as const)(
    "clears both set-ID bits after a regular-file %s mutation",
    (kind) => {
      expect(modeAfterRegularFileMutation(S_IFREG | 0o6755, kind)).toBe(
        S_IFREG | 0o755,
      );
      expect(modeAfterRegularFileMutation(S_IFREG | 0o6600, kind)).toBe(
        S_IFREG | 0o600,
      );
    },
  );

  it.each([
    ["directory", S_IFDIR],
    ["symlink", S_IFLNK],
  ] as const)("leaves a %s unchanged", (_name, type) => {
    expect(modeAfterRegularFileMutation(type | 0o6755, "ownership")).toBe(
      type | 0o6755,
    );
  });
});

describe("NativeMetadataOverlay content transactions", () => {
  it("prepares invalidation without exposing it before content changes", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-native-metadata-"));
    roots.push(root);
    const path = join(root, "file");
    writeFileSync(path, "content");
    const stat = statSync(path, { bigint: true });
    const metadata = new NativeMetadataOverlay();
    metadata.chmod(stat, 0o6755);

    const commit = metadata.prepareNativeContentChange(stat);
    expect(metadata.toStatResult(stat).mode & 0o7777).toBe(0o6755);

    commit();
    expect(metadata.toStatResult(stat).mode & 0o7777).toBe(0o755);
  });
});

function tempRoot(): string {
  const root = mkdtempSync(join(tmpdir(), "kandelo-native-metadata-"));
  roots.push(root);
  return root;
}

const posixHost = process.platform !== "win32";

/** A nanosecond timestamp in milliseconds, as the overlay reports it. */
function milliseconds(ns: bigint): number {
  return Number(ns / 1_000_000n) + Number(ns % 1_000_000n) / 1_000_000;
}

// A guest chmod or chown changes a file's ctime. macOS, Linux and the BSDs
// stamp every timestamp from one clock, so a ctime is never earlier than the
// mtime of a file created before the change; gnulib's test-stat-time checks
// exactly that. The overlay takes the change time from the host file
// system's own clock rather than `Date.now()`.
describe.runIf(posixHost)("NativeMetadataOverlay status changes", () => {
  it("stamps a chmod with the host file system's ctime, leaving native bits", () => {
    const root = tempRoot();
    const earlier = join(root, "earlier");
    const path = join(root, "file");
    writeFileSync(path, "");
    chmodSync(path, 0o640);
    writeFileSync(earlier, "");
    const before = statSync(path, { bigint: true });
    const metadata = new NativeMetadataOverlay();

    metadata.chmod(before, 0o400, stampNativeStatusChange(before, pathAccess(path)));

    const after = statSync(path, { bigint: true });
    expect(Number(after.mode) & 0o7777).toBe(0o640);
    const reported = metadata.toStatResult(after);
    expect(reported.mode & 0o7777).toBe(0o400);
    // A millisecond number this large resolves to about a quarter of a
    // microsecond, so compare to within one.
    expect(reported.ctimeMs).toBeCloseTo(milliseconds(after.ctimeNs), 3);
    expect(after.ctimeNs).toBeGreaterThanOrEqual(
      statSync(earlier, { bigint: true }).mtimeNs,
    );
  });

  it("stamps a chown the same way", () => {
    const root = tempRoot();
    const path = join(root, "file");
    writeFileSync(path, "");
    const before = statSync(path, { bigint: true });
    const metadata = new NativeMetadataOverlay();

    metadata.chown(before, 1000, 1000, stampNativeStatusChange(before, pathAccess(path)));

    const after = statSync(path, { bigint: true });
    const reported = metadata.toStatResult(after);
    expect(reported.uid).toBe(1000);
    expect(reported.ctimeMs).toBeCloseTo(milliseconds(after.ctimeNs), 3);
  });

  it("keeps a new file's creation time as the change time of its mode", () => {
    const root = tempRoot();
    const path = join(root, "file");
    writeFileSync(path, "");
    const created = statSync(path, { bigint: true });
    const metadata = new NativeMetadataOverlay();

    metadata.chmod(created, 0o500, created);

    const reported = metadata.toStatResult(statSync(path, { bigint: true }));
    expect(reported.mode & 0o7777).toBe(0o500);
    expect(reported.ctimeMs).toBeCloseTo(milliseconds(created.ctimeNs), 3);
  });

  it("keeps utimensat's times through a stamped chmod", () => {
    const root = tempRoot();
    const path = join(root, "file");
    writeFileSync(path, "");
    const metadata = new NativeMetadataOverlay();
    metadata.utimensat(path, 1_000_000, 250_000_000, 2_000_000, 750_000_000);
    const before = statSync(path, { bigint: true });

    metadata.chmod(before, 0o600, stampNativeStatusChange(before, pathAccess(path)));

    const reported = metadata.toStatResult(statSync(path, { bigint: true }));
    expect(reported.atimeMs).toBe(1_000_000_250);
    expect(reported.mtimeMs).toBe(2_000_000_750);
  });

  it("leaves a symlink and a set-ID file to the caller", () => {
    const root = tempRoot();
    const target = join(root, "target");
    const link = join(root, "link");
    writeFileSync(target, "");
    symlinkSync(target, link);
    let chmods = 0;
    const counting = {
      chmod: () => { chmods += 1; },
      stat: () => statSync(target, { bigint: true }),
    };

    expect(stampNativeStatusChange(lstatSync(link, { bigint: true }), counting)).toBeUndefined();
    chmodSync(target, 0o2644);
    const setId = statSync(target, { bigint: true });
    if ((Number(setId.mode) & 0o2000) !== 0) {
      expect(stampNativeStatusChange(setId, counting)).toBeUndefined();
    }
    expect(chmods).toBe(0);
  });

  it("leaves a chmod the host refuses to the caller", () => {
    const root = tempRoot();
    const path = join(root, "file");
    writeFileSync(path, "");
    const s = statSync(path, { bigint: true });
    const refusing = {
      chmod: () => { throw Object.assign(new Error("EPERM"), { code: "EPERM" }); },
      stat: () => s,
    };

    expect(stampNativeStatusChange(s, refusing)).toBeUndefined();
  });
});

// Windows has no POSIX permission model: Node's `fs.statSync` reports every
// entry as 0o666 (writable) or 0o444 (read-only), with no execute/search bit
// on directories, and `chmod` can't express POSIX bits. `synthesizePosixMode`
// represents host-backed entries as world-accessible so a privilege-dropped
// guest process can both traverse and write the mounted sandbox (WordPress
// writes its SQLite database, uploads, and cache into it), honoring only the
// read-only attribute Windows does expose. These inputs are exactly what Node
// reports on Windows.
describe("synthesizePosixMode", () => {
  it("gives writable directories full rwx for owner, group, and other", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o666)).toBe(S_IFDIR | 0o777);
  });

  it("keeps read-only directories traversable but not writable", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o444)).toBe(S_IFDIR | 0o555);
  });

  it("maps writable regular files to world read/write (0o666)", () => {
    expect(synthesizePosixMode(S_IFREG | 0o666)).toBe(S_IFREG | 0o666);
  });

  it("maps read-only regular files to 0o444", () => {
    expect(synthesizePosixMode(S_IFREG | 0o444)).toBe(S_IFREG | 0o444);
  });

  it("reports symlinks as 0o777 regardless of the read-only attribute", () => {
    expect(synthesizePosixMode(S_IFLNK | 0o666)).toBe(S_IFLNK | 0o777);
    expect(synthesizePosixMode(S_IFLNK | 0o444)).toBe(S_IFLNK | 0o777);
  });

  it("preserves the file-type bits", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o666) & 0o170000).toBe(S_IFDIR);
    expect(synthesizePosixMode(S_IFREG | 0o666) & 0o170000).toBe(S_IFREG);
  });

  it("gives writable directories other search+write, so lookup and writes succeed", () => {
    // Windows reports writable dirs as 0o666; the uid-dropped worker needs
    // both the search (0o1) and write (0o2) bit as "other".
    expect(synthesizePosixMode(S_IFDIR | 0o666) & 0o003).toBe(0o003);
  });
});
