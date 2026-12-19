import { spawnSync } from "node:child_process";
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  resolveWordPressCoreSource,
  resolveWordPressSqlitePluginSource,
} from "../../images/vfs/scripts/wordpress-source-layout";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { prepareProgramIndexChecker } from "../src/binary-resolver";

const O_RDONLY = 0;
const repoRoot = fileURLToPath(new URL("../..", import.meta.url));
const WORDPRESS_SOURCE_MANIFEST = join(
  repoRoot,
  "images/vfs/manifests/products/wordpress-source.kandelo-manifest",
);
const WORDPRESS_CORE_GUEST_PATH = "/srv/www/html";
const WORDPRESS_SQLITE_PLUGIN_GUEST_PATH =
  `${WORDPRESS_CORE_GUEST_PATH}/wp-content/plugins/sqlite-database-integration`;

/**
 * Bind a staged source tree to one section of the WordPress source fragment
 * and build it with the Rust image builder, as the WordPress and LAMP
 * recipes do. Returns the image, or the builder's error.
 */
function buildSourceSection(
  section: "core" | "sqlite",
  artifact: string,
  root: string,
): KandeloImageFs | string {
  const scratch = mkdtempSync(join(tmpdir(), "wordpress-source-image-"));
  try {
    const empty = join(scratch, "empty");
    mkdirSync(empty);
    const output = join(scratch, "source.kandelo-disk");
    const result = spawnSync(prepareProgramIndexChecker(repoRoot), [
      "vfs-image", "build", `${WORDPRESS_SOURCE_MANIFEST}#${section}`, empty,
      "--standalone-product", "--artifact", `${artifact}=${root}`, "-o", output,
    ], { encoding: "utf8" });
    if (result.status !== 0) return result.stderr;
    const fs = KandeloImageFs.create();
    fs.loadImage(new Uint8Array(readFileSync(output)));
    return fs;
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

function built(image: KandeloImageFs | string): KandeloImageFs {
  if (typeof image === "string") throw new Error(image);
  return image;
}

function readFile(fs: KandeloImageFs, path: string): string {
  const size = fs.stat(path).size;
  const bytes = new Uint8Array(size);
  const fd = fs.open(path, O_RDONLY, 0);
  try {
    expect(fs.read(fd, bytes, null, bytes.byteLength)).toBe(bytes.byteLength);
  } finally {
    fs.close(fd);
  }
  return new TextDecoder().decode(bytes);
}

describe("WordPress product source layout", () => {
  it("patches a sealed WordPress source only in the private LAMP staging copy", () => {
    const root = mkdtempSync(join(tmpdir(), "lamp-sealed-wordpress-"));
    const source = join(root, "source");
    const includes = join(source, "wp-includes");
    const original = join(includes, "class-wpdb.php");
    const tables = join(root, "sql");
    const stage = join(root, "stage");
    const stagedIncludes = join(stage, "wordpress", "wp-includes");
    const staged = join(stagedIncludes, "class-wpdb.php");
    const content = "mysqli_real_connect( $this->dbh, $host, $this->dbuser );\n";

    try {
      mkdirSync(includes, { recursive: true });
      mkdirSync(tables);
      writeFileSync(original, content, { mode: 0o444 });
      chmodSync(includes, 0o555);
      writeFileSync(join(tables, "mysql_system_tables.sql"), "-- system table definitions");
      writeFileSync(join(tables, "mysql_performance_tables.sql"), "-- performance schema definitions");
      writeFileSync(join(tables, "mysql_system_tables_data.sql"), "-- initial system table data");

      const script = fileURLToPath(new URL("../../images/vfs/scripts/stage-wordpress-build.ts", import.meta.url));
      const result = spawnSync(process.execPath, ["--import", "tsx", script, "sources", stage, tables], {
        encoding: "utf8",
        env: { ...process.env, WASM_POSIX_DEP_SOURCE_DIR: source },
      });
      expect(result.status, result.stderr).toBe(0);
      expect(readFileSync(join(stage, "bootstrap-sql"), "utf8")).toBe([
        "use mysql;",
        "-- system table definitions",
        "-- performance schema definitions",
        "-- initial system table data",
        "CREATE DATABASE IF NOT EXISTS wordpress;",
        "",
      ].join("\n"));
      expect(readFileSync(staged, "utf8")).toContain("'p:' . $host");
      expect(readFileSync(original, "utf8")).toBe(content);
      expect(statSync(staged).mode & 0o777).toBe(0o444);
      expect(statSync(original).mode & 0o777).toBe(0o444);
    } finally {
      for (const directory of [includes, stagedIncludes]) {
        if (statSync(directory, { throwIfNoEntry: false })) chmodSync(directory, 0o755);
      }
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("prefers injected WordPress sources without calling fallbacks", () => {
    const repoRoot = "/reviewed/kandelo";
    const fallback = vi.fn(() => "/network-fallback-must-not-run");

    expect(
      resolveWordPressCoreSource(repoRoot, fallback, "/resolver/wordpress"),
    ).toBe(
      "/resolver/wordpress",
    );
    expect(
      resolveWordPressSqlitePluginSource(
        repoRoot,
        fallback,
        "/resolver/wordpress-sqlite",
      ),
    ).toBe("/resolver/wordpress-sqlite");
    expect(fallback).not.toHaveBeenCalled();
  });

  it("uses manifest-backed verified fallbacks outside resolver mode", () => {
    const fallback = vi.fn((packageName: string) => `/cache/${packageName}`);

    expect(resolveWordPressCoreSource("/repo", fallback)).toBe(
      "/cache/wordpress",
    );
    expect(resolveWordPressSqlitePluginSource("/repo", fallback)).toBe(
      "/cache/wordpress-sqlite-integration-source",
    );
    expect(fallback.mock.calls).toEqual([
      ["wordpress", "/repo"],
      ["wordpress-sqlite-integration-source", "/repo"],
    ]);
  });

  it("copies core while explicitly omitting only reviewed generated entries", () => {
    const root = mkdtempSync(join(tmpdir(), "wordpress-vfs-source-"));
    const pluginRoot = mkdtempSync(join(tmpdir(), "wordpress-sqlite-plugin-"));
    try {
      const plugins = join(root, "wp-content", "plugins");
      mkdirSync(plugins, { recursive: true });
      writeFileSync(join(root, "index.php"), "core");
      writeFileSync(join(root, "wp-config.php"), "local config");
      writeFileSync(join(root, "build-state.db"), "database state");
      writeFileSync(join(root, "wp-content", "db.php"), "local drop-in");
      const similarName = join(
        plugins,
        "sqlite-database-integration-copy",
      );
      mkdirSync(similarName);
      writeFileSync(join(similarName, "keep.php"), "kept");
      writeFileSync(join(pluginRoot, "load.php"), "host-only plugin source");
      symlinkSync(
        pluginRoot,
        join(plugins, "sqlite-database-integration"),
      );
      const fs = built(buildSourceSection("core", "wordpress-source", root));

      expect(readFile(fs, `${WORDPRESS_CORE_GUEST_PATH}/index.php`)).toBe(
        "core",
      );
      expect(readFile(
        fs,
        `${WORDPRESS_CORE_GUEST_PATH}/wp-content/plugins/` +
          "sqlite-database-integration-copy/keep.php",
      )).toBe("kept");
      expect(() => fs.lstat(WORDPRESS_SQLITE_PLUGIN_GUEST_PATH)).toThrow();
      expect(() =>
        fs.lstat(`${WORDPRESS_CORE_GUEST_PATH}/wp-config.php`)
      ).toThrow();
      expect(() =>
        fs.lstat(`${WORDPRESS_CORE_GUEST_PATH}/build-state.db`)
      ).toThrow();
      expect(() =>
        fs.lstat(`${WORDPRESS_CORE_GUEST_PATH}/wp-content/db.php`)
      ).toThrow();
    } finally {
      rmSync(root, { recursive: true, force: true });
      rmSync(pluginRoot, { recursive: true, force: true });
    }
  });

  it("rejects a similarly named unexpected core-source symlink", () => {
    const root = mkdtempSync(join(tmpdir(), "wordpress-vfs-source-"));
    try {
      const plugins = join(root, "wp-content", "plugins");
      mkdirSync(plugins, { recursive: true });
      writeFileSync(join(root, "index.php"), "core");
      symlinkSync(
        "index.php",
        join(plugins, "sqlite-database-integration-copy"),
      );
      expect(buildSourceSection("core", "wordpress-source", root)).toMatch(
        /unsupported staged tree entry .*sqlite-database-integration-copy/,
      );
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("materializes the pinned SQLite plugin source at its guest path", () => {
    const source = mkdtempSync(join(tmpdir(), "wordpress-sqlite-source-"));
    try {
      mkdirSync(join(source, "includes"));
      writeFileSync(join(source, "load.php"), "plugin loader");
      writeFileSync(join(source, "includes", "driver.php"), "driver");
      writeFileSync(join(source, "build-state.db"), "excluded state");
      const fs = built(buildSourceSection("sqlite", "sqlite-source", source));

      expect(readFile(
        fs,
        `${WORDPRESS_SQLITE_PLUGIN_GUEST_PATH}/load.php`,
      )).toBe("plugin loader");
      expect(readFile(
        fs,
        `${WORDPRESS_SQLITE_PLUGIN_GUEST_PATH}/includes/driver.php`,
      )).toBe("driver");
      expect(() =>
        fs.lstat(`${WORDPRESS_SQLITE_PLUGIN_GUEST_PATH}/build-state.db`)
      ).toThrow();
    } finally {
      rmSync(source, { recursive: true, force: true });
    }
  });

  it("still rejects every unrelated plugin-source symlink", () => {
    const source = mkdtempSync(join(tmpdir(), "wordpress-sqlite-source-"));
    try {
      writeFileSync(join(source, "load.php"), "plugin loader");
      symlinkSync("load.php", join(source, "unexpected-alias.php"));
      expect(buildSourceSection("sqlite", "sqlite-source", source)).toMatch(
        /unsupported staged tree entry .*unexpected-alias\.php/,
      );
    } finally {
      rmSync(source, { recursive: true, force: true });
    }
  });
});
