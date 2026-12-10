import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../../images/vfs/scripts/filesystem-layout";

const builder = join(import.meta.dirname, "../../images/vfs/scripts/build-sqlite-test-vfs-image.sh");

function buildTestImage(directory: string, source: string, tcl: string, coreutils = false): string {
  // Runtime execution belongs to the upstream SQLite suite. Empty modules
  // let this test check the manifest layout without building its toolchain.
  const program = join(directory, "program.wasm");
  writeFileSync(program, new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
  const output = join(directory, "sqlite-test.kandelo-disk");
  execFileSync("bash", [builder], {
    env: {
      ...process.env,
      SQLITE_TEST_VFS_OUT: output,
      SQLITE_TEST_SOURCE_DIR: source,
      SQLITE_TEST_TCL_DIR: tcl,
      SQLITE_TEST_SQLITE3_WASM: program,
      SQLITE_TEST_TESTFIXTURE_WASM: program,
      SQLITE_TEST_BASH_WASM: program,
      SQLITE_TEST_AWK_WASM: program,
      SQLITE_TEST_DASH_WASM: "",
      SQLITE_TEST_COREUTILS_WASM: coreutils ? program : "",
    },
    stdio: "pipe",
  });
  return output;
}

it("serializes the SQLite test work tree under /var with canonical tool paths", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-sqlite-layout-"));
  try {
    const source = join(directory, "source");
    const tcl = join(directory, "tcl");
    mkdirSync(join(source, "test"), { recursive: true });
    mkdirSync(tcl);
    writeFileSync(join(source, "test/layout.test"), "# upstream test fixture\n");
    writeFileSync(join(source, "discard.o"), "build output");
    mkdirSync(join(source, "testdir"));
    writeFileSync(join(source, "testdir", "test.db"), "previous suite output");
    writeFileSync(join(tcl, "init.tcl"), "# Tcl runtime fixture\n");
    const outputPath = buildTestImage(directory, source, tcl, true);
    const fs = KandeloImageFs.create();
    fs.loadImage(new Uint8Array(readFileSync(outputPath)));
    assertKandeloFilesystemLayout(fs);
    expect(new TextDecoder().decode(fs.readFile("/var/lib/kandelo-tests/sqlite/test/layout.test"))).toBe("# upstream test fixture\n");
    expect(fs.readlink("/var/lib/kandelo-tests/sqlite/testfixture")).toBe("/usr/bin/testfixture");
    expect(fs.readlink("/bin/sh")).toBe("/bin/bash");
    expect(fs.readlink("/usr/bin/awk")).toBe("/usr/bin/gawk");
    expect(fs.readlink("/usr/sbin/chroot")).toBe("/bin/coreutils");
    expect(fs.stat("/tmp").mode & 0o7777).toBe(0o1777);
    expect(() => fs.stat("/var/lib/kandelo-tests/sqlite/discard.o")).toThrow();
    expect(() => fs.stat("/var/lib/kandelo-tests/sqlite/testdir")).toThrow();
    expect(() => fs.stat("/sqlite")).toThrow();
    expect(() => fs.stat("/usr/bin/sh")).toThrow();
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

it("rejects a staged member colliding with a declared SQLite alias", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-sqlite-collision-"));
  try {
    const source = join(directory, "source");
    const tcl = join(directory, "tcl");
    mkdirSync(join(source, "test"), { recursive: true });
    mkdirSync(tcl);
    writeFileSync(join(source, "testfixture"), "unexpected staged testfixture");
    writeFileSync(join(tcl, "init.tcl"), "# Tcl runtime fixture\n");
    expect(() => buildTestImage(directory, source, tcl)).toThrow(/duplicate path.*sqlite\/testfixture/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
