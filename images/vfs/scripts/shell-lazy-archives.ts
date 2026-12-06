import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import {
  ensureDirRecursive,
  writeVfsBinary,
  writeVfsFile,
} from "../../../host/src/vfs/image-helpers";
import {
  extractZipEntry,
  parseZipCentralDirectory,
  type ZipEntry,
} from "../../../host/src/vfs/zip";

import {
  loadLazyArchive,
  registerManifestLazyArchive,
} from "../../../tools/mkrootfs/src/lazy-archive.ts";
import type { ManifestArchive } from "../../../tools/mkrootfs/src/manifest.ts";
import type { ShellLazyArchiveSpec } from "../lib/init/shell-archive-manifests";
export {
  SHELL_CA_BUNDLE,
  SHELL_LAZY_ARCHIVE_SPECS,
  SHELL_LAZY_DATA_ARCHIVE_SPECS,
  shellLazyArchiveAddress,
  type ShellLazyArchiveSpec,
} from "../lib/init/shell-archive-manifests";

/**
 * Every `/etc/profile.d` script the shell image ships, in one call.
 *
 * WHY THIS EXISTS AS A SINGLE ENTRY POINT: two builders produce shell-family
 * images — `shell-vfs-build.ts` (the layered service-demo base) and
 * `source-rootfs-shell-overlay.ts` (the `browser-main-shell` product the
 * browser actually boots). When they each listed the individual
 * `register*ShellProfile` calls, adding one script to the set updated only
 * the builder the author happened to be editing: `00-kandelo-shell.sh` was
 * added to the first and shipped absent from the second, so every
 * shell-family machine lost the maker account's prompt, history file, locale,
 * terminal type, and TLS trust anchors. Adding a script here reaches both
 * images by construction; there is no second list to keep in step.
 */
export function registerShellProfileScripts(
  fs: VfsImageFilesystem,
  includesPackage: (pkg: string) => boolean = () => true,
): void {
  for (const script of SHELL_PROFILE_SCRIPTS) {
    // A partial shell (images/vfs/scripts/shell-selection.ts) omits a script
    // whose package it does not carry: node.sh configuring an absent npm
    // would describe software the image does not have.
    if ("owner" in script && !includesPackage(script.owner)) continue;
    script.register(fs);
  }
}

/**
 * The one list. Each entry pairs the guest path with the registrar that
 * writes it, so "what the images ship" and "what a test may assert" are the
 * same declaration rather than two that can disagree.
 */
const SHELL_PROFILE_SCRIPTS = [
  {
    path: "/etc/profile.d/linux-run.sh",
    register: registerLinuxRunShellProfile,
    owner: "linux-run",
  },
  {
    path: "/etc/profile.d/00-kandelo-shell.sh",
    register: registerDemoShellProfile,
  },
  {
    path: "/etc/profile.d/node.sh",
    register: registerNodeShellProfile,
    owner: "node-browser-bundle",
  },
  {
    path: "/etc/profile.d/man.sh",
    register: registerManShellProfile,
    owner: "mandoc-browser-bundle",
  },
  {
    path: "/etc/profile.d/rust.sh",
    register: registerRustShellProfile,
    owner: "kandelo-rustc",
  },
] as const satisfies ReadonlyArray<{
  path: string;
  register: (fs: VfsImageFilesystem) => void;
  /** The package the script configures, when it configures one. */
  owner?: string;
}>;

/** Guest paths of every script `registerShellProfileScripts` writes. */
export const SHELL_PROFILE_SCRIPT_PATHS: readonly string[] =
  SHELL_PROFILE_SCRIPTS.map((script) => script.path);

export function registerLinuxRunShellProfile(fs: VfsImageFilesystem): void {
  ensureDirRecursive(fs, "/etc/profile.d");
  writeVfsFile(fs, "/etc/profile.d/linux-run.sh", [
    'if [ -n "$HOME" ]; then',
    '  _linux_run_data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"',
    '  case $_linux_run_data_dir in /*) ;; *) _linux_run_data_dir="$HOME/.local/share";; esac',
    '  _linux_run_bin="$_linux_run_data_dir/linux-run/current/bin"',
    '  case :$PATH: in',
    '    *:"$_linux_run_bin":*) ;;',
    '    *) PATH="${PATH:+$PATH:}$_linux_run_bin"; export PATH;;',
    '  esac',
    '  unset _linux_run_bin _linux_run_data_dir',
    'fi',
    '',
  ].join("\n"), 0o644);
}

export function registerRustShellProfile(fs: VfsImageFilesystem): void {
  ensureDirRecursive(fs, "/etc/profile.d");
  // The prebuilt standard library uses musl's time64 ABI on this target.
  writeVfsFile(fs, "/etc/profile.d/rust.sh",
    "export RUST_LIBC_UNSTABLE_MUSL_V1_2_3=1\n", 0o644);
}

// The maker account's interactive identity: prompt, history file, locale,
// terminal type, and the TLS trust anchors curl/wget/etc. expect at their
// well-known paths. `/bin/login -p -f maker` (the image's
// experimental-terminal-session initial program) sets HOME/USER/LOGNAME/PATH
// from /etc/passwd and preserves the caller's TERM, but nothing sets these
// the rest of the way — that used to be the browser app's job (a SHELL_ENV
// array baked into live-setup.ts); it belongs here instead, so every host
// that boots this image (not just the one browser app) gets the same
// interactive shell. Named with a "00-" prefix so it runs before any other
// profile.d script that wants to override a piece of this baseline (e.g.
// the node image's PS1) for its own derived identity.
export function registerDemoShellProfile(fs: VfsImageFilesystem): void {
  ensureDirRecursive(fs, "/etc/profile.d");
  writeVfsFile(
    fs,
    "/etc/profile.d/00-kandelo-shell.sh",
    "# The demo account's interactive shell identity. login sets HOME/USER/\n" +
      "# LOGNAME/PATH from /etc/passwd already; this fills in the rest.\n" +
      'if [ "${HOME:-}" = /home/maker ]; then\n' +
      "  export PS1='\\u@\\h:\\W\\$ '\n" +
      '  export HISTFILE="$HOME/.bash_history"\n' +
      "  export TMPDIR=/tmp\n" +
      "  export LANG=en_US.UTF-8\n" +
      "  export TERM=xterm-256color\n" +
      "  export SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt\n" +
      "  export SSL_CERT_DIR=/etc/ssl/certs\n" +
      "fi\n",
    0o644,
  );
}

/**
 * npm's settings for this image.
 *
 * `node`, `npm` and `npx` come from the `node` lazy-archive above, so they
 * are part of the shell image on every machine it carries, and so are the
 * settings npm needs to run here. The cache goes to `/tmp` because that is
 * the ephemeral scratch mount — npm's default (`$HOME/.npm`) would spend the
 * image's own live-filesystem budget on a package cache. The rest turn off
 * npm's interactive decoration: the funding/audit summaries, the progress
 * bar, and the "new version available" check, which needs a network round
 * trip to the registry that has nothing to do with the command being run.
 *
 * WHY THESE ARE IMAGE-WIDE AND NOT PER-MACHINE: the shell image ships one
 * `/etc/profile.d` shared by every profile it declares. These settings are
 * true of npm wherever it runs in this image; the parts of the old
 * node-image profile that named ONE machine — a `spidermonkey-node$` prompt
 * and a seeded `package.json` in `$HOME` — are deliberately not here. A
 * machine's name now comes from its `identity.title` in
 * `/etc/kandelo/demo.json`, and a bare-shell user must not find a stray
 * `package.json` in their home directory.
 */
export function registerNodeShellProfile(fs: VfsImageFilesystem): void {
  ensureDirRecursive(fs, "/etc/profile.d");
  writeVfsFile(
    fs,
    "/etc/profile.d/node.sh",
    "# npm settings for this image. node/npm/npx arrive from the node\n" +
      "# lazy-archive on first use; the cache lives on the ephemeral /tmp\n" +
      "# scratch mount rather than spending the image's own space, and the\n" +
      "# interactive decoration (funding/audit summaries, progress bar,\n" +
      "# update check) is off.\n" +
      "# Native addons remain explicitly deferred in this initial runtime.\n" +
      "export NODE_OPTIONS=\"${NODE_OPTIONS:+$NODE_OPTIONS }--no-addons\"\n" +
      "if [ -r /etc/ssl/certs/ca-certificates.crt ]; then\n" +
      "  export NODE_EXTRA_CA_CERTS=\"${NODE_EXTRA_CA_CERTS:-/etc/ssl/certs/ca-certificates.crt}\"\n" +
      "fi\n" +
      "export npm_config_cache=/tmp/.npm-cache\n" +
      "export npm_config_registry=https://registry.npmjs.org/\n" +
      "export npm_config_fund=false\n" +
      "export npm_config_audit=false\n" +
      "export npm_config_progress=false\n" +
      "export npm_config_update_notifier=false\n" +
      "export NPM_CONFIG_FUND=false\n" +
      "export NPM_CONFIG_AUDIT=false\n" +
      "export NPM_CONFIG_PROGRESS=false\n" +
      "export NPM_CONFIG_UPDATE_NOTIFIER=false\n",
    0o644,
  );
}

// mandoc's `man` front-end pipes to a pager when stdout is a terminal. Page
// through `less -R` (raw mode so mandoc's bold/overstrike and any SGR escape
// sequences render correctly instead of printing as literal escapes); less
// is a shipped shell lazy-archive dependency and lazy-loads on first use,
// same as coreutils' cat. /etc/man.conf gives the manpath root the docs
// archives fill.
export function registerManShellProfile(fs: VfsImageFilesystem): void {
  ensureDirRecursive(fs, "/etc/profile.d");
  writeVfsFile(
    fs,
    "/etc/profile.d/man.sh",
    "# mandoc: page formatted output through less (raw mode so mandoc's\n" +
      "# bold/overstrike and any SGR escape sequences render correctly\n" +
      "# instead of printing as literal escapes); less is a shell\n" +
      "# lazy-archive dependency and lazy-loads on first use, just like\n" +
      "# coreutils' cat. Search /usr/share/man for man pages.\n" +
      "export MANPAGER='less -R'\n" +
      "export MANPATH=/usr/share/man\n",
    0o644,
  );
}

export interface DeclaredShellLazyArchive {
  spec: ShellLazyArchiveSpec;
  sourcePath: string;
  /** The one exact byte sequence used for indexing and integrity metadata. */
  bytes: Uint8Array;
  entries: ZipEntry[];
  symlinkTargets: Map<string, string>;
  zstdFileSize?: number;
  integrity: {
    compressedBytes: number;
    sha256: string;
  };
}

export type ShellLazyArchiveResolver = (
  resolverPath: string,
  dependency: string,
) => string;

function loadShellArchive(spec: ShellLazyArchiveSpec, resolveArtifact: ShellLazyArchiveResolver) {
  const sourcePath = resolveArtifact(spec.resolverPath, spec.dependency);
  const declaration: ManifestArchive = spec.manifest ?? {
    kind: "lazy-archive",
    url: spec.archiveUrl,
    base: spec.mountPrefix.replace(/\/$/, "") || "/",
    requiredMembers: [spec.requiredMember],
    format: spec.resolverPath.endsWith(".zst") ? "zstd" : "zip",
    fmodePolicy: "fixed",
    uid: 0,
    gid: 0,
    package: spec.dependency,
    lineNumber: 0,
  };
  const loaded = loadLazyArchive(declaration, sourcePath);
  const zstdFileSize = declaration.format === "zstd" ? loaded.zipEntries[0].uncompressedSize : undefined;
  const archive: DeclaredShellLazyArchive = {
    spec, sourcePath, bytes: loaded.bytes,
    entries: zstdFileSize === undefined ? loaded.zipEntries : [],
    symlinkTargets: loaded.symlinkTargets,
    zstdFileSize,
    integrity: { sha256: loaded.integrity.sha256, compressedBytes: loaded.integrity.bytes },
  };
  return { loaded, archive };
}

export function loadDeclaredShellLazyArchive(
  spec: ShellLazyArchiveSpec,
  resolveArtifact: ShellLazyArchiveResolver,
): DeclaredShellLazyArchive {
  return loadShellArchive(spec, resolveArtifact).archive;
}

export function registerDeclaredShellLazyArchive(
  fs: VfsImageFilesystem,
  spec: ShellLazyArchiveSpec,
  resolveArtifact: ShellLazyArchiveResolver,
): DeclaredShellLazyArchive {
  const { loaded, archive } = loadShellArchive(spec, resolveArtifact);
  registerManifestLazyArchive(fs, loaded);
  return archive;
}

// ── NetHack's shared game state ────────────────────────────────────
//
// NetHack keeps saves, scores, bones and its lock file in one directory shared
// by every player (its compiled-in VAR_PLAYGROUND). Distributions make that
// work for any user without letting users touch each other's games: the
// directory and its files belong to group `games`, players cannot write them,
// and the game binary is set-group-ID `games`. This is the layout Debian's
// nethack-common/nethack-console tmpfiles.d entries and Fedora's spec install,
// and it is upstream's own `make install`, which creates `save/` — the step
// whose absence made every save fail with "Cannot open save file.".
//
// Applied after the archive is registered because `/usr/bin/nethack` is one of
// its members. Its set-group-ID bit is honoured because the archive declares a
// digest the kernel checks before serving any member.

/** Must match NETHACK_VAR_PLAYGROUND in packages/registry/nethack/build-nethack.sh. */
export const NETHACK_PLAYGROUND = "/var/games/nethack";
const NETHACK_BINARY = "/usr/bin/nethack";

/** Install NetHack's playground and binary ownership into the shell image. */
export function installNethackGames(fs: VfsImageFilesystem): void {
  if (!fs.isPathDeferred(NETHACK_BINARY)) {
    throw new Error(`${NETHACK_BINARY} must be registered before its game state`);
  }
  const games = groupId(fs, "games");

  ensureDirRecursive(fs, "/var/games");
  for (const dir of [NETHACK_PLAYGROUND, `${NETHACK_PLAYGROUND}/save`]) {
    ensureDirRecursive(fs, dir);
    fs.chown(dir, 0, games);
    fs.chmod(dir, 0o2775);
  }
  // `perm` must exist: NetHack locks by hard-linking to it. The others are
  // pre-created as Debian does so a fresh image already shows their owner.
  for (const name of ["perm", "record", "logfile", "xlogfile"]) {
    const file = `${NETHACK_PLAYGROUND}/${name}`;
    writeVfsFile(fs, file, "", 0o664);
    fs.chown(file, 0, games);
    fs.chmod(file, 0o664);
  }
  // chown before chmod: a chown may clear set-ID, and the chmod restates it.
  fs.chown(NETHACK_BINARY, 0, games);
  fs.chmod(NETHACK_BINARY, 0o2755);
}

function groupId(fs: VfsImageFilesystem, name: string): number {
  let content: string;
  try {
    content = readVfsText(fs, "/etc/group");
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`cannot read /etc/group for group ${name}: ${message}`);
  }
  for (const line of content.split("\n")) {
    const [group, , gid] = line.split(":");
    if (group === name && /^[0-9]+$/.test(gid ?? "")) return Number(gid);
  }
  throw new Error(`/etc/group has no ${name} group`);
}

function readVfsText(fs: VfsImageFilesystem, path: string): string {
  const size = fs.stat(path).size;
  const fd = fs.open(path, 0, 0);
  try {
    const bytes = new Uint8Array(size);
    let offset = 0;
    while (offset < bytes.length) {
      const count = fs.read(fd, bytes.subarray(offset), null, bytes.length - offset);
      if (count <= 0) break;
      offset += count;
    }
    return new TextDecoder().decode(bytes.subarray(0, offset));
  } finally {
    fs.close(fd);
  }
}

// ── Shared runtime terminfo database ───────────────────────────────
//
// Unlike the archives above, the terminfo database is not fetched lazily on
// first use: every ncurses/termcap-linked guest program (less, vim, ...)
// resolves $TERM against /usr/share/terminfo on every run (ncurses is built
// --with-default-terminfo-dir=/usr/share/terminfo), so it must be present
// from boot. It is also small, so materializing it eagerly at build time —
// rather than through the lazy-archive/deferred-tree machinery above — is
// the simplest honest fit.

export const NCURSES_TERMINFO_RUNTIME_FILE = {
  dependency: "ncurses",
  resolverPath: "programs/ncurses/terminfo.zip",
  /** Zip members are rooted at share/terminfo/..., mounted under /usr/. */
  mountPrefix: "/usr/",
  requiredEntry: "share/terminfo/x/xterm-256color",
} as const;

/**
 * Eagerly materialize the package-owned ncurses terminfo database into the
 * image at /usr/share/terminfo. The archive is ncurses's `[[runtime_files]]
 * terminfo.zip` artifact (see packages/registry/ncurses/build-ncurses.sh); the
 * shell composer must never recompile or curate it — it only unpacks the
 * exact declared bytes.
 */
export function populateTerminfoDatabase(
  fs: VfsImageFilesystem,
  resolveArtifact: ShellLazyArchiveResolver,
): void {
  const sourcePath = resolveArtifact(
    NCURSES_TERMINFO_RUNTIME_FILE.resolverPath,
    NCURSES_TERMINFO_RUNTIME_FILE.dependency,
  );
  const bytes = new Uint8Array(readFileSync(sourcePath));
  let entries: ZipEntry[];
  try {
    entries = parseZipCentralDirectory(bytes);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(
      `ncurses terminfo output ${sourcePath} is not a valid ZIP: ${message}`,
    );
  }

  const requiredEntries = entries.filter(
    (entry) =>
      entry.fileName === NCURSES_TERMINFO_RUNTIME_FILE.requiredEntry &&
      !entry.isDirectory &&
      !entry.isSymlink,
  );
  if (requiredEntries.length !== 1) {
    throw new Error(
      `ncurses terminfo output ${sourcePath} must contain exactly one ` +
        `regular ${NCURSES_TERMINFO_RUNTIME_FILE.requiredEntry}; ` +
        `found ${requiredEntries.length}`,
    );
  }

  for (const entry of entries) {
    if (entry.isDirectory) continue;
    if (entry.isSymlink) {
      throw new Error(
        `ncurses terminfo output ${sourcePath} has an unexpected symlink ` +
          `entry ${entry.fileName}`,
      );
    }
    const destPath = `${NCURSES_TERMINFO_RUNTIME_FILE.mountPrefix}${entry.fileName}`;
    ensureDirRecursive(fs, dirname(destPath));
    const data = extractZipEntry(bytes, entry);
    writeVfsBinary(fs, destPath, data, (entry.mode & 0o777) || 0o644);
  }
}
