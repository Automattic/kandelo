# Kandelo Disk Images

::: warning API stability
The disk image format, its metadata, and helper APIs are experimental. If you build disk images, declare the intended kernel ABI and plan to rebuild them after ABI or tooling changes.
:::

A Kandelo disk image is a file containing the programs, files, and settings a computer needs to start. Internally, it stores a virtual filesystem (VFS). It stores directories, files, symlinks, mode bits, ownership, lazy-file metadata, lazy-archive metadata, and optional image metadata. The kernel parses the image itself and serves it as `/`, so a machine boots without recreating thousands of filesystem entries at runtime. The format is read and written only by Rust: the kernel reads it, `cargo xtask vfs-image` builds and edits it with the kernel's own image code, and JavaScript hosts reach the same code through `KandeloImageFs` (`images/vfs/lib/kandelo-image-fs.ts`), a wrapper over the import-free `crates/kandelo-image-module` Wasm module.

## Why `.kandelo-disk`?

Kandelo builds and exports bootable images as `.kandelo-disk`. The extension
identifies a Kandelo disk in a file manager or download list, and the hyphen
keeps the two words easy to read.

Raw and Zstandard-compressed disks share the same suffix so a future native
Kandelo app can register one file association for both. Kandelo detects
compression from the file bytes, and the disk header carries the format
version. This lets the extension stay stable as the format evolves. The
importer also accepts legacy `.vfs` and `.vfs.zst` files.

The host decompresses Zstandard data before passing it to the kernel. The
kernel refuses an image whose ABI, seals or deferred-file sections it cannot
verify. To inspect an image offline, use
`scripts/dev-shell.sh cargo xtask vfs-image describe <image> --format table`.

## When To Use A Disk Image {#when-to-use-a-vfs-image}

Use a disk image when a browser computer needs any of the following.

- an interpreter or shell plus runtime files;
- Unix-style configuration under `/etc`;
- service supervision with dinit;
- many read-only files;
- reproducible launch behavior;
- direct launch from the Kandelo UI with `?vfs=...`.

For a single tiny Wasm program and no filesystem tree, a custom lab can boot the canonical rootfs image and write its files with `writeFileToVfs()`, but that is not the preferred path for user-facing demos.

## Export a Running Computer

Open **More → Export → Export disk image**, then choose **Save image** when the
`.kandelo-disk` is ready. Kandelo holds guest syscalls while capturing the root
filesystem. Open terminals and services continue in the original computer
after the capture. A boot from the export starts a fresh computer with the
captured files. Boot-local storage such as `/tmp` starts empty.

Open **Library → New computer → Import disk image**. Drop or choose a
`.kandelo-disk`, `.vfs`, or `.vfs.zst` file, or enter the image’s full
HTTP(S) URL. Select **Import and boot**
to create a temporary computer in this browser. To retain it, select **Keep
this computer** in the Library. If the image is hosted on another origin, its
server must allow Kandelo to fetch it via CORS.

You can also host the export at a new URL and boot it using `?vfs=...`.
Deferred files and archives in a Kandelo export load on demand from their
original asset URLs. For an image with relative asset references, importing
by URL resolves those references relative to the downloaded image's URL.
When importing a local image you built yourself, use absolute HTTP(S) URLs
for deferred assets that live outside the Kandelo deployment.

## Build From A Manifest

`cargo xtask vfs-image` builds, describes, extracts, and edits disk images.
Run it from the repo root inside the dev shell, `scripts/dev-shell.sh`.

The rootfs wrapper includes the repository's package manifest and writes a
compressed `host/wasm/rootfs.kandelo-disk`. Set `ROOTFS_OUT` to choose a path.

```bash
bash scripts/build-rootfs.sh
```

The partial-image build also writes a compressed disk to
`local-binaries/partial/<image>-partial.kandelo-disk`.

For custom images, use your own source tree and manifest:

```bash
abi=$(sed -nE 's/^pub const ABI_VERSION: u32 = ([0-9]+);$/\1/p' crates/program-abi/src/lib.rs)
scripts/dev-shell.sh cargo xtask vfs-image build ./my-machine.kandelo-manifest ./rootfs \
  -o ./dist/my-machine.kandelo-disk \
  --compress \
  --kernel-abi "$abi"
```

`--kernel-abi` records the ABI in the image metadata, and the kernel refuses an
image declaring a different one. Inode timestamps are set to
`SOURCE_DATE_EPOCH`, or to a fixed reference time when it is unset, so the same
inputs build the same bytes.

## Manifest Grammar

Each non-comment manifest line is one node or archive directive:

```text
<path>  <type>  <mode>  [<uid>]  [<gid>]  [key=value ...]
archive url=<path-or-url> [base=/prefix] [fmode=0644] [dmode=0755] [uid=0] [gid=0]
```

Node types:

| Type | Meaning |
| --- | --- |
| `d` | directory |
| `f` | regular file |
| `l` | symlink |

Images hold no device nodes. The kernel serves `/dev` itself, so a manifest
line with type `c` or `b` is refused.

Common fields:

| Field | Applies To | Meaning |
| --- | --- | --- |
| `src=<path>` | file | Use a source file other than `sourceTree/<path>`. |
| `lazy_url=<url>` | file | Register a URL-backed file stub. |
| `lazy_size=<n>` | file | Required with `lazy_url`. |
| `lazy_sha256=<hex>` | file | Digest the fetched bytes must match; required for a set-ID file. |
| `target=<path>` | symlink | Symlink target. |

Example:

```text
/etc             d  0755  0     0
/home            d  0755  0     0
/home/maker      d  0755  1000  1000
/etc/passwd      f  0644  0     0
/bin/sh          l  0777  0     0  target=/usr/bin/bash
/usr/bin/bash    f  0755  0     0  lazy_url=binaries/programs/wasm32/bash/bash.wasm lazy_size=1234567
archive          url=./runtime.zip base=/usr fmode=0644 dmode=0755 uid=0 gid=0
```

To see how the builder reads a manifest, print its parsed and validated
declarations as JSON. Field names are the manifest keys in camelCase, and
modes are numbers.

```bash
scripts/dev-shell.sh cargo xtask vfs-image entries ./my-machine.kandelo-manifest --json
```

For a manifest split into `# @section` stages, add `--section <name>` for one
stage or `--section '*'` for every stage in order. To check fragments the way a
build combines them, pass several `<manifest>` or `<manifest>#<section>`
arguments; a path declared by any two of them is refused.

## Inspect An Image

```bash
scripts/dev-shell.sh cargo xtask vfs-image describe ./dist/my-machine.kandelo-disk --format table
```

The table starts with the image metadata, then lists every path with its type,
mode, UID, GID and file size. Without `--format table`, `describe` prints JSON
for scripts, including content digests, hard-link groups and deferred files.
Compare two images with `cargo xtask vfs-image diff <a> <b>`.

An image is a KIFS v3 volume, the format saved computers use. Images built
before that are VFSI containers. Every command here reads both and writes
KIFS v3. The JSON from `describe` names the format in `container.format`: 3 is
KIFS v3. Rewrite an older image without other changes with
`cargo xtask vfs-image convert <in> <out>`; `diff` then reports the two as
equivalent.

`describe`, `extract` and `add` load an image the way the kernel does. They
refuse an image built for another kernel ABI, naming both ABI numbers, and an
image whose archive seals do not authenticate.

## Extract And Round Trip

Extract a disk image to a host directory:

```bash
scripts/dev-shell.sh cargo xtask vfs-image extract ./dist/my-machine.kandelo-disk ./out/rootfs \
  --manifest
```

`--manifest` writes `image.kandelo-manifest` in the output directory. It
records every entry's mode, UID and GID, which the host directory cannot hold
when you are not root. Move it out of the tree and pass it to
`vfs-image build` with the directory to rebuild the image.

Extraction refuses an image with deferred files, because their bytes are not
in the image. Hard links are written as separate copies. The output directory
must not exist unless you pass `--force`.

## Patch An Existing Image

Use `vfs-image add` for a small ad-hoc edit. It rewrites the image in place,
keeping its metadata and capacity, and keeps a compressed image compressed:

```bash
scripts/dev-shell.sh cargo xtask vfs-image add ./dist/my-machine.kandelo-disk /etc/motd \
  --file ./motd \
  --mode 0644 \
  --uid 0 \
  --gid 0 \
  --force
```

Other forms:

```bash
scripts/dev-shell.sh cargo xtask vfs-image add ./dist/my-machine.kandelo-disk /opt --dir --mode 0755
scripts/dev-shell.sh cargo xtask vfs-image add ./dist/my-machine.kandelo-disk /bin/sh --symlink /usr/bin/bash --force
```

The parent directory must already exist. `--force` replaces an entry of the
same type only; a symlink's mode is always `0777`.

For repeatable images, prefer changing the source tree or manifest and rebuilding.

## Demo Metadata

Images consumed by the Kandelo UI can include:

```text
/etc/kandelo/demo.json
```

This file lets the image declare presentation preferences, guide actions,
companion HTML, assets, what the machine runs (`init`), optional hints for
the file picker (`exchange`), and whether the demo wants an on-screen touch
control overlay on coarse-pointer devices (`presentation.touchControls`).

The file is not generated at build time. Commit the JSON next to the
package that owns the image, list it in `TRACKED_DEMO_CONFIG_SOURCES`
(`images/vfs/scripts/tracked-demo-config.ts`), and install it from the
image's manifest:

```text
/etc/kandelo/demo.json f 0644 src=packages/registry/my-image/my-demo.json
```

The image builder copies the reviewed file byte-for-byte, so the bytes you
review are the bytes that ship. The tracked file looks like this:

```json
{
  "version": 1,
  "defaultProfile": "my-demo",
  "profiles": {
    "my-demo": {
      "identity": {
        "title": "My demo",
        "summary": "What this machine is, in one line.",
        "accent": "#3858e9",
        "glyph": "my"
      },
      "presentation": {
        "bootPrimary": "syslog",
        "runningPrimary": ["terminal", "syslog"],
        "terminalAccess": "primary",
        "internalsAccess": "drawer"
      },
      "guide": {
        "title": "My demo",
        "groups": [
          {
            "title": "Try it",
            "actions": [
              {
                "id": "run-version",
                "label": "Show version",
                "kind": "terminal.run",
                "payload": "my-program --version"
              }
            ]
          }
        ]
      },
      "exchange": { "label": "Load ROM", "accept": [".rom"] }
    }
  }
}
```

Every block below belongs to a profile. Only `version`, `defaultProfile`,
and `profiles` may appear at the top level; a machine block declared there
is rejected.

A profile may also declare:

- `identity` — `title`, `summary`, `accent` (`#rrggbb`), `glyph` (1–4
  characters), and optionally `packages`.
- `runtime` — `features` (`framebuffer`, `kms`, `evdev-input`,
  `clipboard`) and `requests` (`memoryPages`, `maxWorkers`), which the host
  clamps to its own policy; and optionally `memoryGroup`, the
  [memory group](memory-groups.md)
  the profile's grouped launches start in: `name`, `memory` (a size such as
  `512M`) and `gpu`. Every machine's KMS display is drawn by its GPU
  worker, for programs linked with the kgpu GL driver, which serves only
  the members of the memory group that has the GPU. So `kms` requires a
  `memoryGroup` with `gpu: true`, and a `kms` profile boots only where the
  deployment serves the GPU executor. The Rust GPU switch
  retired two display features, `kgpu-display` and the earlier GL scanout
  feature; an image that still declares either is rejected, with a message
  that names the retired feature.
- `init` — what this machine runs, in exactly one of three shapes:
  `{ "target": "<dinit service>" }` for a bare service name matching
  `/etc/dinit.d/<name>`; `{ "program", "args", "cwd"?, "uid", "gid" }` to
  exec a program in the image directly as pid 1 (`uid` and `gid` are
  required, so the privilege pid 1 gets is stated, not defaulted); or
  `{ "shellCommand": "..." }` for a command run in the machine's login
  shell after boot.
- `web` — `requiredPorts`, `probeHttp` (defaults to true), and an optional
  plain absolute `probePath`.
- `display` — `minWidth`/`minHeight`, the smallest usable surface.
- `defaultProfile`, at the top level — which profile a bare `?vfs=` URL boots.

These blocks are validated and carried in the image today; the Kandelo
browser app does not read them yet.

If metadata changes for a package-backed image, bump that package's `build.toml` `revision` so published archives rebuild.

## Lazy Files And Lazy Archives

Lazy files and archives keep initial downloads small. A VFS image can contain a stub for a large file or archive. The real bytes are fetched only when the guest accesses the path.

Use lazy files for a few large binaries. Use lazy archives for runtime trees with many files, such as Vim runtime data or Python standard-library content.

When hosting an image, host every lazy asset at the URLs encoded in the image, or boot with a `lazyUrlBase` that resolves relative URLs correctly.
