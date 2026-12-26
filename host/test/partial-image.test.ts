import { existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { isExternalLazyReference, normalizeImageOwnedLazyReference } from "../src/vfs/vfs-asset-group-reference";
import { fortranSmokeProbe, zigSmokeProbe } from "./fixtures/optional-shell-compilers";
import {
  KANDELO_DEMO_CONFIG_PATH,
  parseKandeloDemoConfig,
} from "../../web-libs/kandelo-session/src/demo-config";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

// Boots the worktree's partial image (`./run.sh partial <image> <pkg>...`,
// docs/package-management.md "Partial images") the way a developer would:
// Bash from the image, lazy programs resolved on first use from this
// worktree's packages through the Node host's repository resolver. Skipped
// until a partial image exists.
const repoRoot = findRepoRoot();
const partialDir = join(repoRoot, "local-binaries/partial");
const manifestPath = join(partialDir, "partial.json");
const kernelPath = tryResolveBinary("kernel.wasm");

interface PartialManifest {
  image: string;
  file: string;
  sha256: string;
  packages: string[];
  selection: string[];
  activities: string[];
}

const manifest: PartialManifest | null = existsSync(manifestPath)
  ? JSON.parse(readFileSync(manifestPath, "utf8"))
  : null;

/** A program each package installs, to prove it runs from the image. */
const PROBES: Record<string, string> = {
  tmux: "tmux -V",
  "vim-browser-bundle": "vim --version | head -n 1",
  "kandelo-sdk-browser-bundle": "cc --version",
  less: "less --version | head -n 1",
  fbdoom: "test -x /usr/bin/fbdoom && test -x /usr/bin/doom-launch && echo fbdoom-wrapper-ok",
  cargo: "cargo --version",
  rustc: "/usr/libexec/rustc --version",
  "kandelo-rustc": '. /etc/profile.d/rust.sh; test "$RUST_LIBC_UNSTABLE_MUSL_V1_2_3" = 1; rustc --print sysroot',
  "dosbox-pure": "dosbox-pure --info; dos-play --list",
  php: "php -n -d extension=gd.so -r 'if (!extension_loaded(\"gd\")) exit(1); echo \"php-gd-ok\", PHP_EOL;'",
  // Reads the kernel's own message ring and writes to the system log. `-r`
  // keeps the <pri> prefix, which is the part only the kernel can supply: the
  // ring always holds the boot records written when / was loaded, so a
  // machine that reaches this point has something to print. `dmesg -S` reads
  // the same ring through klogctl(), which is the kandelo.klog.v1 program
  // extension, so it proves the import, the worker's forwarding and the
  // kernel request end to end. `logger -s` also writes to standard error,
  // the only way to observe the message on an image with no daemon, since
  // syslog(3) returns void.
  // The `dmesg -r | head -n 1; logger` order is a regression guard. It used to
  // hang: a `/dev/kmsg` reader ended early by `head`, followed by a process
  // opening an AF_UNIX datagram socket, never completed. It was measured as
  // fixed over five consecutive runs, so if it comes back it surfaces here.
  patch: "patch --version | head -n 1",
  // The LLVM binary tools under their binutils names; each name selects the
  // tool's mode, so `ranlib`, `strip` and `addr2line` print their own usage.
  // No plain `readelf` (see docs/posix-status.md).
  clang: "for t in ar ranlib nm strip objcopy objdump llvm-readelf size strings c++filt addr2line; do " +
    "\"$t\" --version | grep -q 'LLVM version' && echo \"llvm-tool-ok $t\"; done; " +
    "readlink /usr/bin/strip; command -v readelf || echo no-readelf",
  "patch-docs": "man -w patch",
  // With no PYTHONHOME, in a plain and in a login shell alike, the
  // interpreter finds its prefix and exec_prefix (the lib-dynload landmark)
  // from the archive's layout, without "Could not find platform dependent
  // libraries".
  "python-browser-bundle": "for login in '' -l; do bash $login -c " +
    "\"python3 -c 'import sys; print(\\\"python-prefix\\\", sys.prefix, sys.exec_prefix)'\" 2>&1; done",
  "ruby-browser-bundle": "ruby -ropenssl -e '" +
    'abort "unexpected SHA-256" unless OpenSSL::Digest::SHA256.hexdigest("abc") == ' +
    '"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"; ' +
    "OpenSSL::SSL::SSLContext.new'",
  cmake: "cmake --version | head -n 1; ctest --version | head -n 1; cpack --version | head -n 1",
  "cmake-docs": "man -w cmake",
  zigcli: [
    "mkdir -p /tmp/zigcli-test",
    "printf 'const answer = 42;\\n// note\\n\\n' > /tmp/zigcli-test/main.zig",
    "tree -m ascii /tmp/zigcli-test",
    "loc -m ascii /tmp/zigcli-test",
    "hexdump --color never --length 5 /tmp/zigcli-test/main.zig",
  ].join("\n"),
  "zigcli-docs": "for tool in tree loc hexdump; do MANPAGER=cat man 1 \"$tool\"; done",
  "wasm-tools": "wasm-tools --version; wasm-tools validate /usr/bin/wasm-tools && echo wasm-tools-validate-ok",
  // xdg-open reaches the image's kandelo-open both ways: through the
  // desktop entry when a display is named, and through BROWSER without one.
  // A stand-in kandelo-publish keeps the URI list each would publish; the
  // real publish needs a page (apps/browser-demos/test/kandelo-exchange-link.spec.ts).
  "xdg-utils": [
    "mkdir -p /tmp/xdg-test",
    "printf '#!/bin/sh\\nfor last; do :; done\\ncp \"$last\" /tmp/xdg-test/published\\n' > /tmp/xdg-test/kandelo-publish",
    "chmod +x /tmp/xdg-test/kandelo-publish",
    'echo "xdg-default $(xdg-mime query default x-scheme-handler/https)"',
    'echo "xdg-browser $(xdg-settings get default-web-browser)"',
    "PATH=/tmp/xdg-test:$PATH WAYLAND_DISPLAY=foo xdg-open https://example.com/foo",
    'echo "xdg-desktop-entry $(cat /tmp/xdg-test/published)"',
    "bash -lc 'PATH=/tmp/xdg-test:$PATH xdg-open https://example.com/bar'",
    'echo "xdg-envvar $(cat /tmp/xdg-test/published)"',
    'xdg-open file:///nonexistent 2>/dev/null || echo "xdg-refused $?"',
  ].join("\n"),
  toybox: "dmesg -r | head -n 1; dmesg -S | head -n 1 | sed 's/^/klog: /'; logger -s -t probe hello 2>&1",
};

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

describe.skipIf(manifest === null || kernelPath === null)("partial image", () => {
  const imageBytes = () => new Uint8Array(readFileSync(join(partialDir, manifest!.file)));

  it("records the selection and only the activities it can run", () => {
    const fs = KandeloImageFs.create();
    fs.loadImage(imageBytes());
    const metadata = KandeloImageFs.readImageMetadata(imageBytes()) as Record<string, unknown>;
    expect(metadata.partialSelection).toEqual({ schema: 1, packages: manifest!.selection });
    const demo = parseKandeloDemoConfig(new TextDecoder().decode(fs.readFile(KANDELO_DEMO_CONFIG_PATH)));
    expect(Object.keys(demo?.profiles ?? {}).sort()).toEqual([...manifest!.activities].sort());
  });

  it("names published members for every deferred file and archive", () => {
    const fs = KandeloImageFs.create();
    fs.loadImage(imageBytes());
    const lazy = fs.lazyEntries();
    const uris = new Set([
      // A demo's sample data loads from its publisher's own address.
      ...lazy.files.filter(file => file.archiveId === 0 && !isExternalLazyReference(file.uri)).map(file => file.uri),
      ...lazy.archives.map(archive => archive.uri),
    ]);
    for (const uri of uris) {
      const relative = normalizeImageOwnedLazyReference(uri).replace(/^assets\//, "");
      const path = join(repoRoot, "local-binaries/source-only-v1", relative);
      expect(existsSync(path), `${uri} must name a published package member at ${path}`).toBe(true);
      expect(statSync(path).isFile(), uri).toBe(true);
    }
  });

  it("boots Bash and runs the named packages' programs", async () => {
    const probes = [
      "grep -m 1 -- '^-----BEGIN CERTIFICATE-----$' /etc/ssl/certs/ca-certificates.crt",
      ...manifest!.packages.filter((name) => name in PROBES).map((name) => PROBES[name]!),
    ];
    if (manifest!.selection.includes("flang-browser-bundle")) {
      probes.push(fortranSmokeProbe(repoRoot));
    }
    if (manifest!.selection.includes("zig-browser-bundle")) {
      probes.push(zigSmokeProbe(repoRoot));
    }
    const script = [
      "set -eu",
      'test "$OSTYPE" = kandelo-musl',
      'test "$MACHTYPE" = wasm32-unknown-kandelo-musl',
      "echo partial-boot-ok",
      ...probes,
    ].join("\n");
    let stdout = "";
    let stderr = "";
    const lazy: string[] = [];
    const host = new NodeKernelHost({
      // Test the explicit opt-in with its selected prepared image. Production
      // hosts never infer this capability from image metadata.
      maxWorkers: 8,
      memoryGroups: TEST_MEMORY_GROUPS,
      rootfsImage: imageBytes(),
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
      onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
      onLazyDownload: (event) => {
        if (event.status !== "progress") lazy.push(`${event.status} ${event.url}${"error" in event ? ` ${String(event.error)}` : ""}`);
      },
    });
    await host.init(arrayBuffer(new Uint8Array(readFileSync(kernelPath!))));
    try {
      if (manifest!.selection.includes("flang-browser-bundle")) {
        const fs = KandeloImageFs.create();
        fs.loadImage(imageBytes());
        for (const path of [
          "/usr/bin/flang",
          "/usr/lib/kandelo/fortran/libflang_rt.runtime.a",
          "/usr/lib/kandelo/fortran/mod/iso_c_binding.mod",
          "/usr/share/man/man1/flang.1",
        ]) {
          expect(fs.isPathDeferred(path), path).toBe(true);
        }
        expect(lazy.some((event) => event.includes("flang.zip"))).toBe(false);
      }
      if (manifest!.selection.includes("zig-browser-bundle")) {
        const fs = KandeloImageFs.create();
        fs.loadImage(imageBytes());
        for (const path of ["/usr/bin/zig", "/usr/lib/zig/std/std.zig", "/usr/share/licenses/zig/LICENSE"]) {
          expect(fs.isPathDeferred(path), path).toBe(true);
        }
        expect(lazy.some((event) => event.includes("zig.zip"))).toBe(false);
      }
      const ordinary = await host.spawnFromVfs('/bin/bash', ['bash', '-c', script], {
        env: ["PATH=/usr/local/bin:/usr/bin:/bin", "HOME=/home/maker", "TERM=xterm", "TMPDIR=/tmp"],
        cwd: "/home/maker",
        uid: 1000,
        gid: 1000,
        stdin: new Uint8Array(),
      });
      expect(await ordinary.exit, `stdout=${stdout}\nstderr=${stderr}\nlazy=${lazy.join("\n")}`).toBe(0);
      expect(stdout).toContain("partial-boot-ok");
      expect(stdout).toContain("-----BEGIN CERTIFICATE-----");
      expect(lazy.some(event => event.startsWith("complete ") && event.includes("ca-certificates.zip"))).toBe(true);
      if (manifest!.packages.includes("vim-browser-bundle")) {
        expect(stdout).toContain("VIM - Vi IMproved");
        expect(lazy.some(event => event.startsWith("complete ") && event.includes("vim.zip"))).toBe(true);
      }
      if (manifest!.packages.includes("kandelo-sdk-browser-bundle")) {
        expect(stdout).toMatch(/clang version/i);
        expect(lazy.some(event => event.startsWith("complete ") && event.includes("kandelo-sdk.zip"))).toBe(true);
      }
      if (manifest!.selection.includes("flang-browser-bundle")) {
        expect(stdout).toMatch(/^fortran-spike-ok 42$/m);
        expect(lazy.some((event) => event.includes("flang.zip"))).toBe(true);
      }
      if (manifest!.selection.includes("zig-browser-bundle")) {
        expect(stdout).toMatch(/^\/usr\/bin\/zig\n0\.17\.1\n(zig build inside Kandelo passed\n){2}/m);
        expect(lazy.some((event) => event.startsWith("complete ") && event.includes("zig.zip"))).toBe(true);
      }
      // The base shell's compatible outputs come from their producer settings.
      // This must work even when no compositor or desktop package was selected.
      const grouped = await host.spawnFromVfs('/bin/bash', ['bash', '-c',
        "printf 'generic-shared-path\\n' | grep shared | sed 's/generic-shared/producer-shared/'"], {
        memoryGroup: memoryGroupOfPages(8192), stdin: new Uint8Array(), env: ['PATH=/bin:/usr/bin'],
      });
      expect(await grouped.exit, stderr).toBe(0);
      expect(stdout).toContain('producer-shared-path');
      // The group ended with its last member.
      await expect.poll(() => host.getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
      if (manifest!.packages.includes("tmux")) expect(stdout).toMatch(/tmux \d/);
      if (manifest!.packages.includes("less")) expect(stdout).toMatch(/less \d+/);
      if (manifest!.packages.includes("fbdoom")) expect(stdout).toContain("fbdoom-wrapper-ok");
      if (manifest!.packages.includes("toybox")) {
        // A record the kernel wrote, carrying the priority it assigned.
        expect(stdout).toMatch(/<\d+>/);
        // The same ring through klogctl(): a `[seconds.microseconds]` stamp
        // that toybox only prints when it parsed the kernel's rendering.
        expect(stdout).toMatch(/klog: \[\s*\d+\.\d{6}\] \S/);
        expect(stdout).toContain("probe: hello");
      }
      if (manifest!.packages.includes("patch")) expect(stdout).toContain("GNU patch 2.8");
      if (manifest!.packages.includes("xdg-utils")) {
        expect(stdout).toContain("xdg-default kandelo-open.desktop\n");
        expect(stdout).toContain("xdg-browser kandelo-open.desktop\n");
        expect(stdout).toContain("xdg-desktop-entry https://example.com/foo\r\n");
        expect(stdout).toContain("xdg-envvar https://example.com/bar\r\n");
        expect(stdout).toMatch(/^xdg-refused [1-4]$/m);
      }
      if (manifest!.packages.includes("clang")) {
        for (const tool of ["ar", "ranlib", "nm", "strip", "objcopy", "objdump", "llvm-readelf", "size", "strings", "c++filt", "addr2line"]) {
          expect(stdout).toContain(`llvm-tool-ok ${tool}\n`);
        }
        // The posix-utils-lite placeholder was displaced, not left beside it.
        expect(stdout).toContain("/usr/bin/llvm-objcopy\n");
        expect(stdout).toContain("no-readelf\n");
      }
      if (manifest!.packages.includes("wasm-tools")) {
        expect(stdout).toContain("wasm-tools 1.263.0");
        expect(stdout).toContain("wasm-tools-validate-ok");
      }
      if (manifest!.packages.includes("python-browser-bundle")) {
        expect(stdout.match(/^python-prefix \/usr \/usr$/gm)).toHaveLength(2);
        expect(stdout).not.toContain("Could not find platform");
      }
      if (manifest!.packages.includes("patch-docs")) {
        expect(stdout).toContain("/usr/share/man/man1/patch.1");
      }
      if (manifest!.packages.includes("cmake")) {
        for (const tool of ["cmake", "ctest", "cpack"]) expect(stdout).toContain(`${tool} version 4.5.0\n`);
      }
      if (manifest!.packages.includes("cmake-docs")) {
        expect(stdout).toContain("/usr/share/man/man1/cmake.1");
      }
      if (manifest!.packages.includes("zigcli")) {
        expect(stdout).toContain("main.zig");
        expect(stdout).toMatch(/Zig\s*\|\s*1\s*\|\s*3\s*\|\s*1\s*\|\s*1\s*\|\s*1/);
        expect(stdout).toContain("63 6f 6e 73 74");
      }
      if (manifest!.packages.includes("zigcli-docs")) {
        expect(stdout).toContain("display a directory tree");
        expect(stdout).toContain("count lines of code");
        expect(stdout).toContain("display file contents in hexadecimal");
      }
      if (manifest!.packages.includes("cargo")) expect(stdout).toContain("cargo 1.97.0-nightly");
      if (manifest!.packages.includes("rustc")) expect(stdout).toContain("rustc 1.97.0-nightly");
      if (manifest!.packages.includes("kandelo-rustc")) expect(stdout).toContain("/usr");
      if (manifest!.packages.includes("dosbox-pure")) {
        expect(stdout).toContain("CPU: x86 interpreter");
        expect(stdout).toContain("keen1");
      }
      if (manifest!.packages.includes("php")) {
        expect(stdout).toContain("php-gd-ok");
        expect(lazy.some((event) => event.startsWith("complete ") && event.endsWith("/php/gd.so"))).toBe(true);
      }
    } finally {
      await host.destroy().catch(() => {});
    }
  }, manifest?.selection.includes("zig-browser-bundle") ? 900_000
    : manifest?.selection.includes("flang-browser-bundle") ? 300_000 : 180_000);

  it("does not carry programs it was not asked for", () => {
    const fs = KandeloImageFs.create();
    fs.loadImage(imageBytes());
    const absent = (path: string) => {
      try { fs.lstat(path); return false; } catch { return true; }
    };
    if (!manifest!.selection.includes("ffmpeg")) expect(absent("/usr/bin/ffmpeg")).toBe(true);
    if (!manifest!.selection.includes("scummvm")) expect(absent("/usr/bin/scummvm")).toBe(true);
    if (!manifest!.selection.includes("php")) expect(absent("/usr/lib/php/extensions/gd.so")).toBe(true);
    if (!manifest!.selection.includes("flang-browser-bundle")) {
      expect(absent("/usr/bin/flang")).toBe(true);
    }
    if (!manifest!.selection.includes("zig-browser-bundle")) {
      expect(absent("/usr/bin/zig")).toBe(true);
      expect(absent("/usr/lib/zig")).toBe(true);
    }
    if (!manifest!.selection.includes("node-browser-bundle")) {
      expect(absent("/etc/profile.d/node.sh")).toBe(true);
    }
  });
});
