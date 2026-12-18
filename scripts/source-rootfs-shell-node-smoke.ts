#!/usr/bin/env -S npx tsx

import { lstatSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { NodeKernelHost } from "../host/src/node-kernel-host";
import { ABI_VERSION } from "../host/src/generated/abi";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../images/vfs/scripts/filesystem-layout";
import type { LazyDownloadEvent } from "../host/src/vfs/lazy-download-event";
import {
  KANDELO_DEMO_CONFIG_PATH,
} from "../web-libs/kandelo-session/src/demo-config";
import {
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
  parseExperimentalTerminalSession,
} from "../web-libs/kandelo-session/src/experimental-terminal-session";
import {
  MAIN_SHELL_VFS_PROFILE_MAX_BYTES,
  assertVfsImageFitsProfile,
  declaredVfsMaxByteLength,
} from "../web-libs/kandelo-session/src/vfs-capacity";
import { checkShellDemoConfig } from "../images/vfs/scripts/shell-demo-contract";
import { CANONICAL_SHELL_SELECTION } from "../images/vfs/scripts/shell-selection";

const {
  imagePath,
  kernelPath,
  terminalSessionConfigPath,
  demoConfigPath,
  demoProfileOverlayPath,
} = parseArgs(process.argv.slice(2));
for (const input of [
  imagePath,
  kernelPath,
  terminalSessionConfigPath,
  demoConfigPath,
  demoProfileOverlayPath,
]) {
  const stat = lstatSync(input);
  if (!stat.isFile() || stat.isSymbolicLink()) {
    throw new Error(`source-rootfs shell smoke input is not a regular file: ${input}`);
  }
}

const imageBytes = new Uint8Array(readFileSync(imagePath));
const kernelBytes = new Uint8Array(readFileSync(kernelPath));
if (!WebAssembly.validate(kernelBytes)) {
  throw new Error(`source-rootfs shell kernel is not valid Wasm: ${kernelPath}`);
}
const metadata = KandeloImageFs.readImageMetadata(imageBytes);
// `byteLength` is the image as read; `maxByteLength` is the ceiling it
// DECLARES it may grow to (the image module records no separate live size).
const capacity = {
  byteLength: imageBytes.byteLength,
  ...KandeloImageFs.readImageCapacity(imageBytes),
};
assertVfsImageFitsProfile(
  capacity,
  MAIN_SHELL_VFS_PROFILE_MAX_BYTES,
  declaredVfsMaxByteLength(metadata),
  imagePath,
);
if (metadata?.kernelAbi !== ABI_VERSION) {
  throw new Error(
    `${imagePath} requires kernel ABI ${String(metadata?.kernelAbi)}, expected ${ABI_VERSION}`,
  );
}

// READ through the module that writes these images. `loadImage` restores the
// declared capacity and authenticates the deferred-tree seals the assertions
// below trust, as part of the load rather than as a separate step a caller
// could drop. It is also the reader that sees the image's in-body `SDEF`
// section, so this smoke test and the image's producer agree on what the
// artifact says.
const fs = KandeloImageFs.create();
fs.loadImage(imageBytes);
assertKandeloFilesystemLayout(fs, "general-purpose");
const terminalSessionConfigBytes = readVfsFile(
  fs,
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
);
expectExactBytes(
  terminalSessionConfigBytes,
  new Uint8Array(readFileSync(terminalSessionConfigPath)),
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
);
const terminalSession = parseExperimentalTerminalSession(
  new TextDecoder("utf-8", { fatal: true }).decode(terminalSessionConfigBytes),
);
if (
  terminalSession.initial.path !== "/bin/login" ||
  terminalSession.initial.argv.join("\0") !==
    ["login", "-p", "-f", "maker"].join("\0") ||
  terminalSession.afterExit?.path !== "/bin/login" ||
  terminalSession.afterExit.argv.join("\0") !== ["login", "-p"].join("\0")
) {
  throw new Error("source-rootfs shell does not preserve its login session contract");
}
// The shell build composes the demo document; check what it composed.
checkShellDemoConfig(
  readVfsFile(fs, KANDELO_DEMO_CONFIG_PATH),
  CANONICAL_SHELL_SELECTION,
  demoProfileOverlayPath,
);

const binBash = fs.stat("/bin/bash");
const posixShell = fs.stat("/bin/sh");
if (
  fs.isPathDeferred("/bin/bash") ||
  fs.isPathDeferred("/bin/sh") ||
  binBash.ino !== posixShell.ino ||
  (binBash.mode & 0o111) === 0
) {
  throw new Error(
    "source-rootfs shell did not eagerly preserve Bash alias identity",
  );
}
if (!fs.isPathDeferred("/bin/grep")) {
  throw new Error("source-rootfs shell unexpectedly materialized unrelated grep bytes");
}
for (const path of ["/bin/dmesg", "/bin/kill", "/usr/bin/man"]) {
  if (!fs.isPathDeferred(path)) {
    throw new Error(`source-rootfs shell unexpectedly materialized ${path}`);
  }
}
if (!readVfsFile(fs, "/etc/man.conf").length) {
  throw new Error("source-rootfs shell has no manual search configuration");
}

const shellBytes = readVfsFile(fs, "/bin/bash");
let stdout = "";
let stderr = "";
const lazyDownloads: LazyDownloadEvent[] = [];
const host = new NodeKernelHost({
  maxWorkers: 4,
  rootfsImage: imageBytes,
  onStdout: (_pid, data) => {
    stdout += new TextDecoder().decode(data);
  },
  onStderr: (_pid, data) => {
    stderr += new TextDecoder().decode(data);
  },
  onLazyDownload: (event) => {
    lazyDownloads.push(event);
  },
});

await host.init(toArrayBuffer(kernelBytes));
try {
  const command = [
    "set -eu",
    'test -n "$BASH_VERSION"',
    "test /bin/bash -ef /bin/sh",
    "test -x /bin/grep",
    "printf 'source-rootfs-shell-node-ok:%s\\n' \"$BASH_VERSION\"",
  ].join("\n");
  const exitCode = await withTimeout(
    host.spawn(toArrayBuffer(shellBytes), ["bash", "-c", command], {
      env: [
        "PATH=/usr/bin:/bin",
        "HOME=/home/maker",
        "USER=maker",
        "TMPDIR=/tmp",
      ],
      cwd: "/home/maker",
      uid: 1000,
      gid: 1000,
      stdin: new Uint8Array(),
    }),
    120_000,
    "source-rootfs shell Node smoke",
  );
  if (
    exitCode !== 0 ||
    !stdout.includes("source-rootfs-shell-node-ok:") ||
    stderr !== ""
  ) {
    throw new Error(
      `source-rootfs Bash exited ${exitCode}; ` +
        `stdout=${JSON.stringify(stdout)} stderr=${JSON.stringify(stderr)}`,
    );
  }
  if (lazyDownloads.length !== 0) {
    throw new Error(
      `image-owned Bash required lazy transport: ${JSON.stringify(lazyDownloads)}`,
    );
  }
  console.log(
    "Source-rootfs shell Node smoke: exact ABI/capacity/config, eager Bash " +
      "alias identity, and offline Bash execution passed.",
  );
} finally {
  await host.destroy().catch(() => {});
}

function parseArgs(args: string[]): {
  imagePath: string;
  kernelPath: string;
  terminalSessionConfigPath: string;
  demoConfigPath: string;
  demoProfileOverlayPath: string;
} {
  const values = new Map<string, string>();
  const allowed = new Set([
    "--image",
    "--kernel",
    "--experimental-terminal-session",
    "--demo-config",
    "--demo-profile-overlay",
  ]);
  for (let index = 0; index < args.length; index += 2) {
    const option = args[index];
    const value = args[index + 1];
    if (
      option === undefined ||
      value === undefined ||
      !allowed.has(option) ||
      values.has(option)
    ) {
      return usage();
    }
    values.set(option, value);
  }
  const image = values.get("--image");
  const kernel = values.get("--kernel");
  const terminalSessionConfig = values.get("--experimental-terminal-session");
  const demoConfig = values.get("--demo-config");
  const demoProfileOverlay = values.get("--demo-profile-overlay");
  if (
    !image ||
    !kernel ||
    !terminalSessionConfig ||
    !demoConfig ||
    !demoProfileOverlay
  ) {
    return usage();
  }
  return {
    imagePath: resolve(image),
    kernelPath: resolve(kernel),
    terminalSessionConfigPath: resolve(terminalSessionConfig),
    demoConfigPath: resolve(demoConfig),
    demoProfileOverlayPath: resolve(demoProfileOverlay),
  };
}

function usage(): never {
  throw new Error(
    "usage: npx tsx scripts/source-rootfs-shell-node-smoke.ts " +
      "--image <shell.kandelo-disk> --kernel <kernel.wasm> " +
      "--experimental-terminal-session <experimental-terminal-session.json> " +
      "--demo-config <demo.json> --demo-profile-overlay <profiles.json>",
  );
}

function readVfsFile(fs: KandeloImageFs, path: string): Uint8Array {
  const stat = fs.stat(path);
  if ((stat.mode & 0xf000) !== 0x8000) {
    throw new Error(`${path} is not a regular file`);
  }
  const fd = fs.open(path, 0, 0);
  try {
    const bytes = new Uint8Array(stat.size);
    let offset = 0;
    while (offset < bytes.byteLength) {
      const count = fs.read(fd, bytes.subarray(offset), null, bytes.byteLength - offset);
      if (count <= 0 || count > bytes.byteLength - offset) {
        throw new Error(`${path} produced ${offset} bytes, expected ${bytes.byteLength}`);
      }
      offset += count;
    }
    return bytes;
  } finally {
    fs.close(fd);
  }
}

function expectExactBytes(
  actual: Uint8Array,
  expected: Uint8Array,
  label: string,
): void {
  if (
    actual.byteLength !== expected.byteLength ||
    !actual.every((byte, index) => byte === expected[index])
  ) {
    throw new Error(`${label} differs from its tracked source bytes`);
  }
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

async function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
  label: string,
): Promise<T> {
  let timeout: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_resolve, reject) => {
        timeout = setTimeout(
          () => reject(new Error(`${label} timed out after ${timeoutMs}ms`)),
          timeoutMs,
        );
      }),
    ]);
  } finally {
    if (timeout !== undefined) clearTimeout(timeout);
  }
}
