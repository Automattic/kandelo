import { describe, it, expect } from "vitest";
import { matchesTreeExclusion, parseManifest, parseManifestSection } from "../src/manifest.ts";

it("parses staged tree exclusions and matches their declared scope", () => {
  const entries = parseManifest("/var/test d 0755 artifact=source package=demo tree_exclude=.git,build/,*.o");
  expect(entries).toEqual([expect.objectContaining({ treeExclude: [".git", "build/", "*.o"] })]);
  expect(matchesTreeExclusion(".git", ".git")).toBe(true);
  expect(matchesTreeExclusion("nested/.git", ".git")).toBe(false);
  expect(matchesTreeExclusion("build", "build/")).toBe(false);
  expect(matchesTreeExclusion("build/output", "build/")).toBe(true);
  expect(matchesTreeExclusion("nested/discard.o", "*.o")).toBe(true);
});

it("rejects staged tree exclusions on other nodes and invalid relative paths", () => {
  expect(() => parseManifest("/var/test f 0644 artifact=source package=demo tree_exclude=.git"))
    .toThrow("tree_exclude=");
  for (const pattern of ["../source", "/source", "build//", "test,,foo", "**/*.o"]) {
    expect(() => parseManifest(`/var/test d 0755 artifact=source package=demo tree_exclude=${pattern}`))
      .toThrow("tree_exclude=");
  }
});

it("selects an install section without changing source line numbers", () => {
  const manifest = "# @section files\n/etc/test d 0755\n# @section links\n/bin/test l 0777 target=/usr/bin/test\n";
  expect(parseManifestSection(manifest, "links", "image.kandelo-manifest")).toEqual([
    expect.objectContaining({ path: "/bin/test", lineNumber: 4 }),
  ]);
  expect(parseManifest(manifest)).toHaveLength(2);
  expect(() => parseManifestSection(manifest, "missing", "image.kandelo-manifest")).toThrow("missing section missing");
  expect(() => parseManifestSection(manifest + "# @section links\n", "links", "image.kandelo-manifest"))
    .toThrow("duplicate section links");
});

it("stops selecting a section when an included stage begins", () => {
  const manifest = [
    "# @section files",
    "/etc/test d 0755",
    "# @include common.kandelo-manifest#shared",
    "/etc/not-in-files d 0755",
  ].join("\n");
  expect(parseManifestSection(manifest, "files", "image.kandelo-manifest")).toEqual([
    expect.objectContaining({ path: "/etc/test", lineNumber: 2 }),
  ]);
});

it("parses replacement of an inherited lazy archive by an eager archive", () => {
  const old = "kandelo-lazy:programs/runtime.zip";
  expect(parseManifest(`archive url=new.zip replaces_archive=${old}`)).toEqual([
    expect.objectContaining({ replacesArchive: old }),
  ]);
  for (const line of [
    "archive url=new.zip replaces_archive=old.zip",
    "archive url=new.zip replaces_archive=kandelo-lazy:../old.zip",
    `lazy-archive url=new.zip required=member replaces_archive=${old}`,
  ]) {
    expect(() => parseManifest(line)).toThrow("replaces_archive=");
  }
});

it("parses a named group and metadata for an existing lazy archive member", () => {
  const path = "/usr/bin/game f 2755 0";
  const member = "archive_member=kandelo-lazy:programs/game.zip package=game";
  expect(parseManifest(`${path} group=games ${member}`)).toEqual([
    expect.objectContaining({
      path: "/usr/bin/game", mode: 0o2755, group: "games",
      archiveMember: "kandelo-lazy:programs/game.zip", package: "game",
    }),
  ]);
  expect(() => parseManifest(`${path} 60 group=games ${member}`)).toThrow("without a numeric GID");
  expect(() => parseManifest(`${path} ${member} src=other`)).toThrow("metadata-only file");
  expect(() => parseManifest(`${path} archive_member=game.zip package=game`)).toThrow("kandelo-lazy:");
  expect(() => parseManifest(`${path} archive_member=kandelo-lazy:game.zip`)).toThrow("package=");
});

it("parses policies for inherited regular files and directories", () => {
  expect(parseManifest([
    "/etc d 0755 chmod=always",
    "/etc/passwd f 0644 src=passwd inherit=prefer",
    "/etc/services f 0644 inherit=required",
    "/sbin/daemon f 0755 artifact=daemon package=daemon inherit=set:daemon",
  ].join("\n"))).toEqual([
    expect.objectContaining({ chmod: "always" }),
    expect.objectContaining({ inherit: "prefer" }),
    expect.objectContaining({ inherit: "required" }),
    expect.objectContaining({ inherit: "set:daemon" }),
  ]);
  expect(() => parseManifest("/etc/services f 0644 src=services inherit=required")).toThrow("needs a file with no source");
  expect(() => parseManifest("/etc/passwd f 0644 inherit=set:../escape")).toThrow("expected inherit=");
  expect(() => parseManifest("/etc/passwd f 0644 chmod=always")).toThrow("applies to a directory");
});

describe("manifest parser — directories, files, symlinks, devices", () => {
  describe("directories", () => {
    it("parses a directory entry", () => {
      expect(parseManifest("/tmp  d  1777  0  0\n")).toEqual([
        { kind: "node", path: "/tmp", type: "d", mode: 0o1777, uid: 0, gid: 0, lineNumber: 1 },
      ]);
    });

    it("parses a nested directory with non-zero uid/gid", () => {
      expect(parseManifest("/var/log  d  0755  100  200\n")).toEqual([
        { kind: "node", path: "/var/log", type: "d", mode: 0o755, uid: 100, gid: 200, lineNumber: 1 },
      ]);
    });
  });

  describe("regular files", () => {
    it("parses a file entry without explicit src", () => {
      expect(parseManifest("/etc/passwd  f  0644  0  0\n")).toEqual([
        { kind: "node", path: "/etc/passwd", type: "f", mode: 0o644, uid: 0, gid: 0, lineNumber: 1 },
      ]);
    });

    it("parses a file entry with src= override", () => {
      expect(parseManifest("/etc/foo  f  0644  0  0  src=configs/foo\n")).toEqual([
        { kind: "node", path: "/etc/foo", type: "f", mode: 0o644, uid: 0, gid: 0, src: "configs/foo", lineNumber: 1 },
      ]);
    });

    it("parses a lazy file entry", () => {
      expect(parseManifest("/usr/bin/find  f  0755  0  0  lazy_url=binaries/find.wasm  lazy_size=12345\n")).toEqual([
        {
          kind: "node",
          path: "/usr/bin/find",
          type: "f",
          mode: 0o755,
          uid: 0,
          gid: 0,
          lazyUrl: "binaries/find.wasm",
          lazySize: 12345,
          lineNumber: 1,
        },
      ]);
    });

    it("rejects lazy files missing their paired size or URL", () => {
      expect(() => parseManifest("/usr/bin/find  f  0755  0  0  lazy_url=binaries/find.wasm\n")).toThrow(/lazy_size=/);
      expect(() => parseManifest("/usr/bin/find  f  0755  0  0  lazy_size=12345\n")).toThrow(/lazy_url=/);
    });

    it("rejects lazy files combined with src=", () => {
      expect(() => parseManifest("/usr/bin/find  f  0755  0  0  src=find.wasm  lazy_url=binaries/find.wasm  lazy_size=12345\n")).toThrow(/cannot combine/);
    });

    // The manifest is the earliest place "set-ID, and the bytes come from
    // somewhere else" is expressible, so it is where that combination is
    // refused. The kernel demotes rather than refuses, because by then the
    // image already exists and may not be ours; here it does not exist yet.
    it("rejects a set-user-ID lazy file that declares no digest", () => {
      expect(() =>
        parseManifest("/usr/bin/sudo  f  4755  0  0  lazy_url=binaries/sudo.wasm  lazy_size=12345\n")
      ).toThrow(/no lazy_sha256=/);
    });

    it("rejects a set-group-ID lazy file that declares no digest", () => {
      expect(() =>
        parseManifest("/usr/bin/wall  f  2755  0  0  lazy_url=binaries/wall.wasm  lazy_size=99\n")
      ).toThrow(/no lazy_sha256=/);
    });

    // Refused rather than ignored, and until now untested. A malformed digest
    // silently becoming "no digest" would turn a typo into an unverified
    // binary, and the whole value of the field is that its ABSENCE is
    // deliberate. Uppercase hex is the case worth naming: it looks correct to
    // a reader and is not the value the kernel will compare against.
    it("refuses a lazy_sha256= that is not 64 lowercase hex characters", () => {
      const line = (digest: string) =>
        `/usr/bin/find  f  0755  0  0  lazy_url=binaries/find.wasm  lazy_size=12345  lazy_sha256=${digest}\n`;
      for (const bad of [
        "abc",
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
      ]) {
        expect(() => parseManifest(line(bad)), `"${bad.slice(0, 8)}…" must be refused`)
          .toThrow(/64 lowercase hex/);
      }
    });

    it("accepts a set-user-ID lazy file once it declares one", () => {
      const [node] = parseManifest(
        "/usr/bin/sudo  f  4755  0  0  lazy_url=binaries/sudo.wasm  lazy_size=12345  lazy_sha256="
          + "b".repeat(64) + "\n",
      );
      expect(node).toMatchObject({ path: "/usr/bin/sudo", mode: 0o4755, lazyDigest: "b".repeat(64) });
    });

    // The refusal is about DEFERRED bytes, not about set-ID. A resident setuid
    // binary is in the image, so the image vouches for it by carrying it, and
    // demanding a digest there would be asking a file to hash itself.
    it("leaves a resident set-user-ID file alone", () => {
      const [node] = parseManifest("/usr/bin/sudo  f  4755  0  0  src=sudo.wasm\n");
      expect(node).toMatchObject({ path: "/usr/bin/sudo", mode: 0o4755 });
    });
  });

  describe("in-place materialization", () => {
    it("parses an eager overlay with an explicit artifact", () => {
      expect(parseManifest("/bin/tool f 0755 artifact=tool.wasm package=tool materialize=in-place"))
        .toMatchObject([{ path: "/bin/tool", artifact: "tool.wasm", materialize: "in-place" }]);
    });

    it.each([
      "/bin/tool f 0755",
      "/bin/tool f 0755 artifact=tool lazy_url=kandelo-lazy:tool",
      "/bin/tool f 0755 src=tool replaces=/bin/tool",
      "/bin/tool l 0777 target=/bin/other",
    ])("rejects materialization on %s", (entry) => {
      expect(() => parseManifest(`${entry} materialize=in-place`))
        .toThrow(/requires an eager src= or artifact= file without replaces=/);
    });

    it("rejects unknown materialization values", () => {
      expect(() => parseManifest("/bin/tool f 0755 src=tool materialize=copy"))
        .toThrow(/expected materialize=in-place/);
    });
  });

  describe("symlinks", () => {
    it("parses a symlink with target=", () => {
      expect(parseManifest("/etc/localtime  l  0777  0  0  target=/usr/share/zoneinfo/UTC\n")).toEqual([
        {
          kind: "node",
          path: "/etc/localtime",
          type: "l",
          mode: 0o777,
          uid: 0,
          gid: 0,
          target: "/usr/share/zoneinfo/UTC",
          lineNumber: 1,
        },
      ]);
    });

    it("rejects a symlink missing target=", () => {
      expect(() => parseManifest("/etc/localtime  l  0777  0  0\n")).toThrow(/target=/);
    });

    it("rejects a symlink with empty target= value", () => {
      expect(() => parseManifest("/etc/localtime  l  0777  0  0  target=\n")).toThrow(
        /target.*empty|empty.*target/i,
      );
    });
  });

  describe("character devices", () => {
    it("parses a char device with major= minor=", () => {
      expect(parseManifest("/dev/null  c  0666  0  0  major=1  minor=3\n")).toEqual([
        {
          kind: "node",
          path: "/dev/null",
          type: "c",
          mode: 0o666,
          uid: 0,
          gid: 0,
          major: 1,
          minor: 3,
          lineNumber: 1,
        },
      ]);
    });

    it("rejects a char device missing major=", () => {
      expect(() => parseManifest("/dev/null  c  0666  0  0  minor=3\n")).toThrow(/major=/);
    });

    it("rejects a char device missing minor=", () => {
      expect(() => parseManifest("/dev/null  c  0666  0  0  major=1\n")).toThrow(/minor=/);
    });
  });

  describe("block devices", () => {
    it("parses a block device with major= minor=", () => {
      expect(parseManifest("/dev/loop0  b  0660  0  0  major=7  minor=0\n")).toEqual([
        {
          kind: "node",
          path: "/dev/loop0",
          type: "b",
          mode: 0o660,
          uid: 0,
          gid: 0,
          major: 7,
          minor: 0,
          lineNumber: 1,
        },
      ]);
    });

    it("rejects a block device missing major= and minor=", () => {
      expect(() => parseManifest("/dev/loop0  b  0660  0  0\n")).toThrow(/major=|minor=/);
    });
  });

  describe("comments and whitespace", () => {
    it("ignores blank lines", () => {
      expect(parseManifest("\n\n/tmp  d  1777  0  0\n\n")).toHaveLength(1);
    });

    it("ignores full-line comments", () => {
      expect(parseManifest("# this is a comment\n/tmp  d  1777  0  0\n")).toHaveLength(1);
    });

    it("ignores trailing comments after entries", () => {
      const entries = parseManifest("/tmp  d  1777  0  0  # trailing\n");
      expect(entries).toEqual([
        { kind: "node", path: "/tmp", type: "d", mode: 0o1777, uid: 0, gid: 0, lineNumber: 1 },
      ]);
    });

    it("ignores comments with leading whitespace", () => {
      expect(parseManifest("   # indented comment\n/tmp  d  1777  0  0\n")).toHaveLength(1);
    });

    it("tolerates tabs and multiple spaces between fields", () => {
      const entries = parseManifest("/tmp\td\t1777\t0\t0\n");
      expect(entries[0]).toMatchObject({ path: "/tmp", type: "d", mode: 0o1777 });
    });

    it("preserves # inside extra values (symlink target with hash)", () => {
      const entries = parseManifest("/etc/foo  l  0644  0  0  target=/path/with#hash\n");
      expect(entries[0]).toMatchObject({ target: "/path/with#hash" });
    });

    it("strips full-line comments starting at column 0", () => {
      expect(parseManifest("# comment at start\n/tmp  d  1777  0  0\n")).toHaveLength(1);
    });

    it("strips indented full-line comments", () => {
      expect(parseManifest("  # indented comment\n/tmp  d  1777  0  0\n")).toHaveLength(1);
    });

    it("strips trailing comments preceded by whitespace", () => {
      const entries = parseManifest("/etc/foo  f  0644  0  0  # trailing comment\n");
      expect(entries[0]).toMatchObject({ path: "/etc/foo", type: "f" });
      expect(entries[0]).not.toHaveProperty("src");
    });

    it("preserves # inside src= value with no preceding whitespace", () => {
      const entries = parseManifest("/etc/foo  f  0644  0  0  src=foo#bar\n");
      expect(entries[0]).toMatchObject({ src: "foo#bar" });
    });
  });

  describe("uid/gid defaults", () => {
    it("defaults uid and gid to 0 when omitted", () => {
      expect(parseManifest("/tmp  d  1777\n")).toEqual([
        { kind: "node", path: "/tmp", type: "d", mode: 0o1777, uid: 0, gid: 0, lineNumber: 1 },
      ]);
    });

    it("defaults gid to 0 when only uid given", () => {
      expect(parseManifest("/tmp  d  1777  42\n")).toEqual([
        { kind: "node", path: "/tmp", type: "d", mode: 0o1777, uid: 42, gid: 0, lineNumber: 1 },
      ]);
    });
  });

  describe("mode parsing", () => {
    it("parses octal mode without leading 0", () => {
      expect(parseManifest("/tmp  d  755\n")[0]).toMatchObject({ mode: 0o755 });
    });

    it("parses octal mode with leading 0", () => {
      expect(parseManifest("/tmp  d  0755\n")[0]).toMatchObject({ mode: 0o755 });
    });

    it("rejects non-octal digits in mode", () => {
      expect(() => parseManifest("/tmp  d  0888\n")).toThrow(/line 1.*mode|invalid octal/);
    });

    it("rejects non-numeric mode", () => {
      expect(() => parseManifest("/tmp  d  abcd\n")).toThrow(/mode|invalid octal/);
    });
  });

  describe("error reporting", () => {
    it("reports 1-indexed line numbers", () => {
      expect(() => parseManifest("\n\n/x  q  0644\n")).toThrow(/line 3/);
    });

    it("reports unknown node types", () => {
      expect(() => parseManifest("/x  q  0644\n")).toThrow(/unknown type.*"q"/);
    });

    it("reports too few fields", () => {
      expect(() => parseManifest("/x  d\n")).toThrow(/line 1/);
    });

    it("reports unknown extra fields", () => {
      expect(() => parseManifest("/x  f  0644  0  0  bogus=value\n")).toThrow(/line 1.*bogus|unknown field/);
    });

    it("reports malformed extras (no = sign)", () => {
      expect(() => parseManifest("/x  f  0644  0  0  bogus\n")).toThrow(/line 1/);
    });

    it("rejects non-absolute paths", () => {
      expect(() => parseManifest("etc/passwd  f  0644  0  0\n")).toThrow(/absolute|path/);
    });

    it("includes sourcePath in errors when provided", () => {
      expect(() => parseManifest("/x  q  0644\n", "image.kandelo-manifest")).toThrow(/image\.kandelo-manifest/);
    });

    it("reports invalid integer for uid", () => {
      expect(() => parseManifest("/x  d  0755  abc  0\n")).toThrow(/integer|invalid/);
    });
  });

  describe("archive directive", () => {
    it("parses archive with all fields specified", () => {
      expect(
        parseManifest("archive  url=./vim.zip  base=/usr  fmode=0644  fmode_policy=preserve-executable  dmode=0755  uid=10  gid=20\n"),
      ).toEqual([
        {
          kind: "archive",
          url: "./vim.zip",
          base: "/usr",
          fmode: 0o644,
          fmodePolicy: "preserve-executable",
          dmode: 0o755,
          uid: 10,
          gid: 20,
          lineNumber: 1,
        },
      ]);
    });

    it("parses archive with only url= and applies defaults", () => {
      expect(parseManifest("archive  url=./system.zip\n")).toEqual([
        {
          kind: "archive",
          url: "./system.zip",
          base: "/",
          fmode: 0o644,
          fmodePolicy: "fixed",
          dmode: 0o755,
          uid: 0,
          gid: 0,
          lineNumber: 1,
        },
      ]);
    });

    it("rejects archive without url=", () => {
      expect(() => parseManifest("archive  base=/usr\n")).toThrow(/url=.*required|requires url=/);
    });

    it("rejects archive with empty url= value", () => {
      expect(() => parseManifest("archive  url=\n")).toThrow(/url.*empty|empty.*url/i);
    });

    it("rejects archive with non-octal fmode", () => {
      expect(() => parseManifest("archive  url=./x.zip  fmode=0888\n")).toThrow(
        /invalid octal|fmode/,
      );
    });

    it("rejects archive with non-octal dmode", () => {
      expect(() => parseManifest("archive  url=./x.zip  dmode=abc\n")).toThrow(
        /invalid octal|dmode/,
      );
    });

    it.each(["", "archive", "fixed,legacy"])(
      "rejects invalid archive fmode_policy=%j",
      (policy) => {
        expect(() =>
          parseManifest(`archive  url=./x.zip  fmode_policy=${policy}\n`),
        ).toThrow(/invalid fmode_policy.*expected fixed, preserve-executable or preserve/);
      },
    );

    it("rejects archive with non-decimal uid", () => {
      expect(() => parseManifest("archive  url=./x.zip  uid=abc\n")).toThrow(/invalid integer|uid/);
    });

    it("rejects archive with non-absolute base=", () => {
      expect(() => parseManifest("archive  url=./x.zip  base=usr/local\n")).toThrow(
        /base.*absolute|absolute.*base/i,
      );
    });

    it("rejects archive with empty base= value", () => {
      expect(() => parseManifest("archive  url=./x.zip  base=\n")).toThrow(/base.*empty|empty.*base/i);
    });

    it("rejects archive with unknown field", () => {
      expect(() => parseManifest("archive  url=./x.zip  foo=bar\n")).toThrow(
        /unknown archive field.*"foo"/,
      );
    });

    it("rejects archive with malformed extra (no = sign)", () => {
      expect(() => parseManifest("archive  url=./x.zip  bogus\n")).toThrow(/archive field|bad/);
    });

    it("preserves = characters in url= value (e.g. query strings)", () => {
      expect(parseManifest("archive  url=./x.zip?v=1&t=2\n")[0]).toMatchObject({
        url: "./x.zip?v=1&t=2",
      });
    });

    it("preserves # in url= when no preceding whitespace (consistent with comment stripping)", () => {
      expect(parseManifest("archive  url=./x.zip#frag\n")[0]).toMatchObject({
        url: "./x.zip#frag",
      });
    });

    it("reports archive errors with line numbers", () => {
      expect(() => parseManifest("\n\narchive  base=/usr\n")).toThrow(/line 3/);
    });

    it("includes sourcePath in archive errors when provided", () => {
      expect(() => parseManifest("archive  base=/usr\n", "image.kandelo-manifest")).toThrow(/image\.kandelo-manifest/);
    });
  });

  describe("mixed manifest (nodes + archives)", () => {
    it("parses nodes and archives interleaved with correct kind discriminators", () => {
      const text = [
        "# mixed manifest",
        "/etc           d  0755  0  0",
        "archive        url=./system.zip  base=/usr",
        "/etc/passwd    f  0644  0  0",
        "archive        url=./vim.zip  base=/usr/share/vim  fmode=0644",
        "/dev/null      c  0666  0  0  major=1  minor=3",
        "",
      ].join("\n");
      const entries = parseManifest(text);
      expect(entries).toHaveLength(5);
      expect(entries.map((e) => e.kind)).toEqual([
        "node",
        "archive",
        "node",
        "archive",
        "node",
      ]);
      // Discriminator narrows: archive entries have url, nodes have path.
      const archives = entries.filter((e) => e.kind === "archive");
      expect(archives.map((a) => a.kind !== "node" ? a.url : undefined)).toEqual(["./system.zip", "./vim.zip"]);
      const nodes = entries.filter((e) => e.kind === "node");
      expect(nodes.map((n) => n.path)).toEqual(["/etc", "/etc/passwd", "/dev/null"]);
    });
  });

  describe("multiple entries", () => {
    it("parses several entries on consecutive lines", () => {
      const text = [
        "# rootfs manifest",
        "/etc            d  0755  0  0",
        "/etc/passwd     f  0644  0  0",
        "/etc/localtime  l  0777  0  0  target=/usr/share/zoneinfo/UTC",
        "/dev/null       c  0666  0  0  major=1  minor=3",
        "",
      ].join("\n");
      const entries = parseManifest(text);
      expect(entries).toHaveLength(4);
      expect(entries.map((e) => (e as { path: string }).path)).toEqual([
        "/etc",
        "/etc/passwd",
        "/etc/localtime",
        "/dev/null",
      ]);
    });
  });
});

describe("package-backed manifest entries", () => {
  it("parses a lazy archive with multiple required members and metadata", () => {
    expect(parseManifest(
      "lazy-archive url=https://example.test/tool.zip src=programs/tool.zip base=/usr " +
      "required=bin/tool,share/help fmode=0750 dmode=0755 uid=3 gid=4 package=tool",
    )).toMatchObject([{
      kind: "lazy-archive", url: "https://example.test/tool.zip", src: "programs/tool.zip",
      base: "/usr", requiredMembers: ["bin/tool", "share/help"], fmode: 0o750,
      dmode: 0o755, uid: 3, gid: 4, package: "tool",
    }]);
  });

  it("parses a resolver-backed lazy file and its package-owned alias", () => {
    expect(parseManifest(
      "/bin/app f 4755 artifact=programs/app.wasm lazy_url=kandelo-lazy:programs/app.wasm package=app\n" +
      "/bin/alias l 0777 target=/bin/app package=app",
    )).toMatchObject([
      { artifact: "programs/app.wasm", lazyUrl: "kandelo-lazy:programs/app.wasm", package: "app" },
      { target: "/bin/app", package: "app" },
    ]);
  });

  it.each([
    ["lazy-archive url=app.zip", /requires required=/],
    ["lazy-archive url=app.zip required=", /canonical relative/],
    ["lazy-archive url=app.zip required=../x", /canonical relative/],
    ["lazy-archive url=app.zip required=x,x", /unique/],
    ["lazy-archive url=app.zip required=x url=other.zip", /duplicate/],
    ["lazy-archive url=x.zst required=x,y format=zstd", /exactly one/],
    ["lazy-archive url=x.zip required=x format=zstd", /\.zst URL/],
    ["lazy-archive url=x.tar required=x format=tar", /format=/],
    ["lazy-archive url=x.zip required=x lazy_sha256=123", /unknown archive field/],
    ["/bin/app f 0755 artifact=app src=other", /cannot be combined/],
    ["/bin/app l 0777 target=/bin/other artifact=app", /file or directory/],
    ["/bin/app f 0755 artifact=app package=../app", /invalid package/],
  ] as const)("rejects %s", (line, error) => {
    expect(() => parseManifest(line, "test.kandelo-manifest")).toThrow(error);
  });
});

it("parses named overlay entries and validates replacement paths", () => {
  expect(parseManifest("/bin/tool f 0755 id=tool replaces=/bin/tool,/bin/alias")[0])
    .toMatchObject({ id: "tool", replaces: ["/bin/tool", "/bin/alias"] });
  expect(() => parseManifest("/bin/tool f 0755 replaces=/usr/../bin/tool"))
    .toThrow(/canonical absolute paths/);
});

describe("product overlay inputs", () => {
  it("parses a staged directory and its package-relative source", () => {
    expect(parseManifest("/usr/share/tool d 0750 12 34 artifact=runtime artifact_src=share/tool package=tool")).toMatchObject([
      { kind: "node", path: "/usr/share/tool", type: "d", mode: 0o750, uid: 12, gid: 34,
        artifact: "runtime", artifactSource: "share/tool", package: "tool" },
    ]);
  });

  it.each(["", "/usr/share", "../share", "share//tool", "share/./tool", "share/tool/", "share\\tool"])(
    "rejects a noncanonical artifact source %j",
    source => {
      expect(() => parseManifest(`/target d 0755 artifact=runtime artifact_src=${source} package=tool`)).toThrow(/canonical package-relative path/);
    },
  );

  it("requires a bound artifact and package for a staged source", () => {
    expect(() => parseManifest("/target d 0755 artifact_src=share/tool package=tool")).toThrow(/artifact_src=/);
    expect(() => parseManifest("/target d 0755 artifact=runtime artifact_src=share/tool")).toThrow(/artifact_src=/);
    expect(() => parseManifest("/target d 0755 artifact=runtime lazy_url=kandelo-lazy:runtime package=tool")).toThrow(/only apply to regular files/);
  });

  it("parses additional package requirements on an owned overlay node", () => {
    expect(parseManifest("/rule f 0644 src=rule package=importer requires=python,unzip")).toMatchObject([
      { package: "importer", requires: ["python", "unzip"] },
    ]);
  });

  it.each([
    "/rule f 0644 src=rule requires=python",
    "/rule f 0644 src=rule package=importer requires=",
    "/rule f 0644 src=rule package=importer requires=python,python",
    "/rule f 0644 src=rule package=importer requires=python,../unzip",
  ])("rejects invalid package requirements in %s", line => {
    expect(() => parseManifest(line)).toThrow(/requires/);
  });
});
