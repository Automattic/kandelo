/**
 * Prepare the guest root of the Kandelo CI base image (images/ci-base/).
 *
 * Usage (in the dev shell; build-ci-base-image.sh is the supported caller):
 *   npx tsx images/ci-base/prepare-guest-image.ts <image.kandelo-disk> <out-dir>
 *
 * It works in two steps:
 *   - writes every lazy file's bytes into the image, so a CI job, which
 *     starts a fresh container, never fetches a package again (see "No lazy
 *     packages" in docs/plans/2026-12-10-kandelo-ci-container-design.md).
 *     It boots the composed shell image on the Node host, reads each lazy
 *     file through the host, which fetches and checks it, and writes the
 *     bytes into the same file of an image it edits with `KandeloImageFs`,
 *     keeping its inode, owner, mode and links. An export keeps a fetched
 *     lazy file lazy, so reading alone is not enough;
 *   - boots the result and, as root, writes Homebrew's settings to
 *     /etc/homebrew/brew.env,
 *     creates /.dockerenv and gives /usr/local to the guest user, so the
 *     daemon can serve it from the container's /usr/local
 *     (`seedFromImage`, which requires one owner).
 *
 * It writes to <out-dir>: rootfs.kandelo-disk, with no lazy entries left;
 * kernel.wasm, the kernel the image's programs were built for; and
 * guest-programs.txt, every program path in /bin, /sbin, /usr/bin and
 * /usr/sbin, where the image installs the shim.
 *
 * WHY the image is filled outside the guest: copying the files inside the
 * guest (tar to tar) ran the kernel out of memory. On a root booted from
 * image bytes, the guest's first read of a lazy file loads the whole file
 * into kernel memory, which keeps it, and the copy is kernel memory too, so
 * the 409 MB of lazy files in December 2026 needed more than the kernel's
 * 1 GiB. The host's reads are bounded and the image module holds one copy.
 *
 * WHY TypeScript: it drives `NodeKernelHost`, which exists only as a
 * TypeScript API, and edits the image with the image builder's
 * `KandeloImageFs`.
 */
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { resolveBinary } from "../../host/src/binary-resolver";
import { NodeKernelHost } from "../../host/src/node-kernel-host";
import { MAX_VFS_FILE_RANGE_BYTES } from "../../host/src/vfs/file-range";
import { KandeloImageFs } from "../vfs/lib/kandelo-image-fs";

/** The guest user: Kandelo's `maker`, uid and gid 1000, as in upstream Homebrew's image. */
const GUEST_UID = 1000;
const GUEST_GID = 1000;

/**
 * Homebrew's settings for a Kandelo machine. The first three are the
 * agreed Kandelo settings (kandelo-dev/homebrew-core AGENTS.md).
 *
 * HOMEBREW_TEST_TIMEOUT_SECS: upstream's `brew test` stops a test after
 * 300 s. `brew test ncurses` took 11m24s (684 s) in a Kandelo guest with
 * /usr/local seeded and SDK tool delegation on, on a busy Apple Silicon Mac
 * in December 2026 (Automattic/kandelo#1966), against 1m03s natively. 1800
 * s leaves that test 2.6 times its measured time. Lower it as process start
 * and delegation get faster. Upstream's test.rb reads it as private API, so
 * the image that installs Homebrew checks that it still does.
 *
 * HOMEBREW_BOOTSNAP_GEM_PATH: Homebrew loads bootsnap, which keeps its Ruby
 * files compiled and its load path listed between commands, only when this
 * names bootsnap's library. Homebrew sets it for its Portable Ruby, which
 * ships bootsnap, and leaves it to the environment for a system Ruby.
 * Kandelo's Ruby ships bootsnap as Portable Ruby does
 * (packages/registry/ruby/README.md, "Homebrew's bootsnap").
 *
 * HOMEBREW_NO_VERIFY_ATTESTATIONS: TEMPORARY, revisit (see "Verify Kandelo
 * bottles' build attestations" in docs/future-improvements.md). `brew
 * test-bot --only-formulae` sets HOMEBREW_VERIFY_ATTESTATIONS for
 * homebrew/core, which on Kandelo is kandelo-dev/homebrew-core. Verifying
 * then installs `gh` from homebrew/core, which has no `gh` formula for
 * Kandelo, and checks each bottle against Homebrew's own attestations,
 * which Kandelo's bottles don't have. So test-bot could pour no bottle,
 * and failed installing the dependencies of the formula it built (ncurses).
 * Upstream's setting turns verification off. Only test-bot turns it on,
 * so Homebrew outside this image is unaffected.
 */
const BOOTSNAP_GEM_PATH = "/usr/lib/ruby/4.0.0/bootsnap";
const BREW_ENV = `HOMEBREW_NO_INSTALL_FROM_API=1
HOMEBREW_BREW_GIT_REMOTE=https://github.com/kandelo-dev/brew
HOMEBREW_CORE_GIT_REMOTE=https://github.com/kandelo-dev/homebrew-core
HOMEBREW_TEST_TIMEOUT_SECS=1800
HOMEBREW_BOOTSNAP_GEM_PATH=${BOOTSNAP_GEM_PATH}
HOMEBREW_NO_VERIFY_ATTESTATIONS=1
`;

const ROOT_SETUP = `set -eu
install -d -m 0755 /etc/homebrew
cat > /etc/homebrew/brew.env <<'EOF'
${BREW_ENV}EOF
chmod 0644 /etc/homebrew/brew.env
# Homebrew requires this path; a Ruby that moved it would turn bootsnap off.
test -f ${BOOTSNAP_GEM_PATH}.rb
# setup-homebrew and Homebrew take a machine with /.dockerenv for a container.
: > /.dockerenv
# The runner's OS check reads ID from /etc/*release; it must not be alpine.
grep -qx 'ID=kandelo' /etc/os-release
install -d -m 0755 /usr/local /usr/local/bin /usr/local/sbin
chown -R ${GUEST_UID}:${GUEST_GID} /usr/local
# /bin/sh is dash, as on the Ubuntu runners Homebrew's Linux CI uses.
# Configure scripts and make recipes run /bin/sh, and dash starts each
# simple command with posix_spawn, one process start where bash's fork
# and exec cost two. Kandelo's other images keep bash as /bin/sh.
ln -sf "$(command -v dash)" /bin/sh
/bin/sh -c 'test -z "$BASH_VERSION"'
`;

const PROGRAM_DIRS = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];

/** `KandeloImageFs.writeFileChunk` takes at most 64 KiB a call. */
const IMAGE_WRITE_BYTES = 64 * 1024;

const S_IFMT = 0o170000;
const S_IFREG = 0o100000;
const S_IFLNK = 0o120000;

/**
 * Write each lazy file's bytes into the same file of `image`: read it
 * through `host`, which waits for the fetch and checks the declared digest,
 * and write it in place, which keeps the inode, so the owner and every link
 * to it stay.
 */
async function fillLazyFiles(host: NodeKernelHost, image: KandeloImageFs): Promise<{ files: number; bytes: number }> {
  const counts = { files: 0, bytes: 0 };
  for (const entry of image.lazyEntries().files) {
    const before = image.lstat(entry.path);
    if (!before.deferred) continue; // another link to an inode already filled
    if (entry.size === 0) image.writeFileChunk(entry.path, 0, new Uint8Array(0), before.mode & 0o7777, true);
    for (let offset = 0; offset < entry.size; offset += MAX_VFS_FILE_RANGE_BYTES) {
      const bytes = await host.readFileRangeFromVfs(entry.path, offset, Math.min(MAX_VFS_FILE_RANGE_BYTES, entry.size - offset));
      if (bytes === null) throw new Error(`cannot read ${entry.path}`);
      for (let at = 0; at < bytes.byteLength; at += IMAGE_WRITE_BYTES) {
        image.writeFileChunk(entry.path, offset + at, bytes.subarray(at, at + IMAGE_WRITE_BYTES), before.mode & 0o7777, offset + at === 0);
      }
      counts.bytes += bytes.byteLength;
    }
    // A write clears set-user-ID and set-group-ID, as POSIX requires.
    if (image.lstat(entry.path).mode !== before.mode) image.chmod(entry.path, before.mode & 0o7777);
    const after = image.lstat(entry.path);
    if (after.deferred || after.ino !== before.ino || after.mode !== before.mode || after.uid !== before.uid
      || after.gid !== before.gid || after.size !== entry.size) {
      throw new Error(`filling ${entry.path} changed it: ${JSON.stringify(before)} became ${JSON.stringify(after)}`);
    }
    counts.files++;
  }
  return counts;
}

/** Every program path in the program directories: executable files and links. */
async function listPrograms(host: NodeKernelHost): Promise<string[]> {
  const programs: string[] = [];
  for (const dir of PROGRAM_DIRS) {
    for (const entry of (await host.readDirFromVfs(dir)) ?? []) {
      if (entry.name === "." || entry.name === "..") continue;
      const type = entry.mode & S_IFMT;
      const path = `${dir}/${entry.name}`;
      if (type === S_IFLNK) {
        const target = await host.statVfsPath(path);
        if (target !== null && (target.mode & S_IFMT) === S_IFREG && (target.mode & 0o111) !== 0) programs.push(path);
      } else if (type === S_IFREG && (entry.mode & 0o111) !== 0) {
        programs.push(path);
      }
    }
  }
  return programs.sort();
}

async function runAsRoot(host: NodeKernelHost, what: string, script: string, stdin?: Uint8Array): Promise<void> {
  const { exit } = await host.spawnFromVfs("/bin/bash", ["bash", "-c", script], {
    uid: 0,
    gid: 0,
    cwd: "/",
    env: ["PATH=/usr/sbin:/usr/bin:/sbin:/bin", "HOME=/root"],
    stdin,
  });
  const status = await exit;
  if (status !== 0) throw new Error(`${what} exited with status ${status}`);
}

/** The image's lazy entries: what is left to fetch, and a sample of paths. */
function lazyEntries(image: Uint8Array): { paths: string[]; archives: number } {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  const lazy = fs.lazyEntries();
  return { paths: lazy.files.map((entry) => entry.path), archives: lazy.archives.length };
}

async function exportImage(host: NodeKernelHost): Promise<Uint8Array> {
  // Processes the setup started may still be retiring.
  for (let attempt = 0; ; attempt++) {
    try {
      return await host.exportRootfsImage();
    } catch (error) {
      if (attempt >= 120 || !String(error).includes("quiescent")) throw error;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }
}

async function main(): Promise<void> {
  const [input, outDir] = process.argv.slice(2);
  if (input === undefined || outDir === undefined) {
    throw new Error("usage: prepare-guest-image.ts <image.kandelo-disk> <out-dir>");
  }
  mkdirSync(outDir, { recursive: true });
  const kernelPath = resolveBinary("kernel.wasm");
  const kernel = readFileSync(kernelPath);
  const boot = async (rootfsImage: Uint8Array): Promise<NodeKernelHost> => {
    const host = new NodeKernelHost({
      rootfsImage,
      onStdout: (_pid, data) => process.stdout.write(data),
      onStderr: (_pid, data) => process.stderr.write(data),
    });
    await host.init(kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength));
    return host;
  };
  const began = Date.now();

  const inputImage = new Uint8Array(readFileSync(input));
  const editable = KandeloImageFs.create();
  editable.loadImage(inputImage);
  const fetching = await boot(inputImage);
  try {
    const filled = await fillLazyFiles(fetching, editable);
    console.log(`prepare-guest-image: filled ${filled.files} lazy files, ${filled.bytes} bytes, in ${Date.now() - began} ms`);
  } finally {
    await fetching.destroy();
  }
  // The image builders stamp every inode with one time, so the same inputs
  // give the same bytes; the filled files were just written.
  editable.setExportTimestamp(0);
  const filledImage = editable.exportImage();

  let image: Uint8Array;
  let programs: string[];
  const host = await boot(filledImage);
  try {
    await runAsRoot(host, "root setup", ROOT_SETUP);
    programs = await listPrograms(host);
    image = await exportImage(host);
  } finally {
    await host.destroy();
  }

  const left = lazyEntries(image);
  if (left.paths.length > 0 || left.archives > 0) {
    const sample = left.paths.slice(0, 10).join(", ");
    throw new Error(`the image still has ${left.paths.length} lazy files and ${left.archives} lazy archives: ${sample}`);
  }

  writeFileSync(join(outDir, "rootfs.kandelo-disk"), image);
  copyFileSync(kernelPath, join(outDir, "kernel.wasm"));
  writeFileSync(join(outDir, "guest-programs.txt"), `${programs.join("\n")}\n`);
  console.log(`prepare-guest-image: ${image.byteLength} bytes, ${programs.length} programs, in ${Date.now() - began} ms`);
}

main().catch((error: unknown) => {
  console.error(error);
  process.exit(1);
});
