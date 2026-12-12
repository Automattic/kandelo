/**
 * `/var/log` is part of the image now.
 *
 * It used to be a tmpfs scratch mount, which the kernel synthesised on every
 * machine whether or not the image shipped the directory. It is durable now, so
 * it lives on the root filesystem and an image that lacks it has no `/var/log`:
 * opening `/var/log/messages` fails with ENOENT (the kernel side of that is
 * `an_image_with_no_var_log_content_still_mounts` in
 * `crates/runtime-core/src/rootfs.rs`). The kernel does not create the
 * directory at boot, because the host enables journal persistence after the
 * image loads and the journal's recovery assumes the loaded tree is unmodified.
 *
 * So the guarantee is a contract on the image producers, pinned here:
 * the canonical rootfs declares the directory, and every image builder that
 * names a path beneath it provides the directory itself.
 */
import { describe, expect, it } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { readProductManifest } from "../../images/vfs/scripts/product-manifest";
import { findRepoRoot } from "../src/binary-resolver";

const root = findRepoRoot();

describe("/var/log is provided by the image", () => {
  it("is declared by the canonical rootfs manifest", () => {
    const manifest = readFileSync(join(root, "rootfs.kandelo-manifest"), "utf8");
    expect(manifest).toMatch(/^\/var\/log\s+d\s+0755\s+0\s+0\b/m);
  });

  // SOURCE SCAN, not a behavioural test: the builders cannot be run here (they
  // need package binaries). The behavioural half is the `addDinitInit` test in
  // `dinit-image-helpers.test.ts`, which proves the helper creates the
  // directory. This scan proves each builder that mentions `/var/log` either
  // calls that helper or creates the directory itself.
  const scripts = join(root, "images", "vfs", "scripts");
  // Files that mention /var/log but do not build an image root of their own.
  const notRoots: Record<string, string> = {
    "dinit-image-helpers.ts": "the helper that creates the directory",
    "smtp-capture-helpers.ts": "adds a service to an image whose builder ran addDinitInit",
    "wordpress-first-boot.ts": "adds a service to an image whose builder ran addDinitInit",
    "mariadb-image-helpers.ts":
      "checks against the shared MariaDB writable layout",
    "wordpress-preinstall.ts":
      "boots the image build-wp/build-lamp already built with addDinitInit",
    "stage-wordpress-build.ts":
      "boots the build snapshots with the WordPress and LAMP manifests' dinit stages",
  };
  const creates = /addDinit(?:Init|Manifest)\(|ensureDirRecursive\(\s*fs,\s*"\/var\/log"\s*\)/;

  const mentioning = readdirSync(scripts)
    .filter((name) => name.endsWith(".ts"))
    .filter((name) => readFileSync(join(scripts, name), "utf8").includes("/var/log"));

  it("installs /var/log through the Nginx PHP image's dinit layer", () => {
    expect(readFileSync(join(root, "images/vfs/manifests/products/nginx-php.kandelo-manifest"), "utf8"))
      .toContain("# @include dinit.kandelo-manifest#runtime");
    expect(readProductManifest("dinit#runtime")).toContainEqual(
      expect.objectContaining({ kind: "node", type: "d", path: "/var/log", mode: 0o755 }),
    );
  });

  it("installs /var/log through the Ruby Todo image's base section", () => {
    expect(readFileSync(join(scripts, "build-ruby-todo-vfs-image.sh"), "utf8"))
      .toContain("images/vfs/manifests/products/ruby-todo.kandelo-manifest#*");
    expect(readProductManifest("ruby-todo#base")).toContainEqual(
      expect.objectContaining({ kind: "node", type: "d", path: "/var/log", mode: 0o755 }),
    );
  });

  it("installs the production MariaDB directories through shared stages", () => {
    const manifest = readFileSync(join(root, "images/vfs/manifests/products/mariadb.kandelo-manifest"), "utf8");
    expect(manifest).toContain("# @include dinit.kandelo-manifest#runtime");
    expect(manifest).toContain("# @include mariadb-writable.kandelo-manifest#writable");
  });

  it("installs logging and a private MariaDB test vardir", () => {
    const testBuilder = readFileSync(join(scripts, "build-mariadb-test-vfs-image.sh"), "utf8");
    expect(testBuilder).toContain("dinit.kandelo-manifest#runtime");
    expect(testBuilder).toContain('vfs-image build "$manifest#layout"');
    const layout = readProductManifest("mariadb-test#layout");
    const vardir = "/var/lib/kandelo-tests/mariadb/var";
    const writableDirectories = [
      "/var/log/mysql",
      "/run/mysqld",
      vardir,
      `${vardir}/mysqld.1/data`,
      `${vardir}/log`,
      `${vardir}/tmp`,
    ];
    for (const path of writableDirectories) {
      expect(layout).toContainEqual(
        expect.objectContaining({ kind: "node", type: "d", path, mode: 0o775, uid: 101, gid: 101 }),
      );
    }
    expect(layout).toContainEqual(
      expect.objectContaining({ kind: "node", type: "d", path: "/tmp", mode: 0o1777 }),
    );
    expect(layout.some(entry => entry.kind === "node"
      && (entry.path === "/var/lib/mysql" || entry.path.startsWith("/var/lib/mysql/")))).toBe(false);
  });

  it("installs /var/log through the WordPress image's dinit layer", () => {
    for (const name of ["wordpress", "lamp"]) {
      const manifest = readFileSync(join(root, `images/vfs/manifests/products/${name}.kandelo-manifest`), "utf8");
      expect(manifest, name).toContain("# @include dinit.kandelo-manifest#runtime");
    }
  });

  for (const name of mentioning.filter((n) => !(n in notRoots))) {
    it(`${name} creates /var/log itself`, () => {
      expect(readFileSync(join(scripts, name), "utf8")).toMatch(creates);
    });
  }

  // A helper that names /var/log is exempt above only because the builders
  // that call it create the directory. Hold those callers to the contract
  // even when they never spell /var/log themselves.
  const helperImport = /from\s+"\.\/(?:mariadb-image-helpers|wordpress-preinstall)"/;
  const helperCallers = readdirSync(scripts)
    .filter((name) => name.endsWith(".ts") && !(name in notRoots))
    .filter((name) => helperImport.test(readFileSync(join(scripts, name), "utf8")));

  for (const name of helperCallers) {
    it(`${name} creates /var/log for the helpers it calls`, () => {
      expect(readFileSync(join(scripts, name), "utf8")).toMatch(creates);
    });
  }
});
