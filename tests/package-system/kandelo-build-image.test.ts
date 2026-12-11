import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

function dependsOn(manifest: string): string[] {
  const text = readFileSync(new URL(`../../${manifest}`, import.meta.url), "utf8");
  const list = /^depends_on = \[([\s\S]*?)\]/m.exec(text)?.[1] ?? "";
  return [...list.matchAll(/"([^"]+)"/g)].map((match) => match[1]!);
}

describe("kandelo-build-image package", () => {
  it("depends on the rootfs's packages and the guest toolchain", () => {
    // The image rebuilds the canonical rootfs with every output resident;
    // a package the rootfs gains must reach the image too.
    expect(dependsOn("packages/registry/kandelo-build-image/package.toml")).toEqual([
      ...dependsOn("packages/registry/rootfs/package.toml"),
      "kandelo-sdk-browser-bundle@23.1.3",
      "clang@23.1.3",
      "perl-browser-bundle@5.40.3",
      "python-browser-bundle@3.13.3",
      // BUILD_IMAGE_ARCHIVE_TOOL_IDS.
      "tar@1.35",
      "gzip@1.13",
      "bzip2@1.0.8",
      "xz@5.6.2",
      // The GNU build tools, one entry per images/vfs/manifests/shell/shell.kandelo-manifest package.
      "autoconf@2.73",
      "automake@1.20",
      "libtool@2.6.2",
      "autoconf-archive@2026.11.11",
      "gettext@1.0",
      "help2man@1.49.3",
      "texinfo@7.3",
      "pkgconf@3.0.10",
      "bison@3.8.2",
      "gperf@3.3",
      "ninja@1.13.2",
      "meson@1.12.1",
      "cmake@4.5.0",
    ]);
  });
});
