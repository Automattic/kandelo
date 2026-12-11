# mkrootfs

CLI for building, inspecting, extracting, and augmenting kandelo
VFS rootfs images.

## Usage

```
mkrootfs build   <manifest> <sourceTree> -o <image>
mkrootfs build   <manifest> <sourceTree> -o <image> --kernel-abi <n>
mkrootfs inspect <image> [--metadata]
mkrootfs extract <image> <outDir> [--manifest]
mkrootfs add     <image> <path> <src> [--mode=0644] [--uid=0] [--gid=0]
```

Run via `npx tsx tools/mkrootfs/src/index.ts ...` from the repo root, or
install the bin shim with `npm install` and invoke `mkrootfs ...`.

`mkrootfs build` produces byte-reproducible inode timestamps. It sets every
allocated inode's atime, mtime, and ctime in the serialized image to
`SOURCE_DATE_EPOCH` (whole Unix seconds), or to Kandelo's reference instant
(`KANDELO_REFERENCE_EPOCH_SECONDS` in `crates/shared/src/lib.rs`, 1772944691:
the first Kandelo commit's time) when the variable is unset. Not epoch zero:
software reads a timestamp of 0 as "no timestamp". This normalization affects
only the image snapshot; it does not change the running kernel's clock or
ordinary runtime snapshots.

`mkrootfs extract --manifest` writes `image.kandelo-manifest` in the output
directory with the image's ownership and permissions.

## ZIP archive ingestion

Every manifest node path must be a canonical absolute POSIX path. `mkrootfs`
rejects repeated separators plus `.` and `..` components instead of allowing
the image writer to resolve a spelling that validation did not inspect.

`archive` manifest entries accept canonical relative POSIX member paths. The
builder rejects absolute paths, backslashes, NUL bytes, empty components, and
`.` or `..` components rather than normalizing archive input into a different
VFS path. The `base` mount point must likewise be a canonical absolute POSIX
path. The builder also rejects file-type collisions and members nested below
an archive file or symlink before writing any filesystem state.

ZIP member names must be valid UTF-8 that round-trips to the exact central
directory bytes. Lossy replacement-character decoding is rejected.

Unix ZIP symlinks are stored as VFS symlinks. Their target payload must be
non-empty, NUL-free, valid UTF-8 that round-trips to the original bytes. The
target itself is preserved verbatim, so relative targets such as
`../../shared/curl` retain their POSIX resolution semantics. Archive `uid` and
`gid` apply to links; symlink permissions use the VFS's fixed `0777` mode.

Regular archive files use the directive's `fmode` (default `0644`) for every
member by default. This `fmode_policy=fixed` behavior deliberately ignores ZIP
permissions and remains the safe choice for untrusted archives. A trusted ZIP
whose executable metadata is part of its distribution contract can opt into
`fmode_policy=preserve-executable`. That policy adds only the `0111` bits from
Unix central-directory entries to `fmode`; non-Unix entries and non-executable
Unix entries stay at `fmode`. Archive read/write, set-ID, and sticky bits are
never imported, while `uid`, `gid`, `dmode`, and the remaining file mode bits
remain manifest-controlled.

For example:

```text
archive url=package.zip base=/opt/kandelo/package fmode=0644 fmode_policy=preserve-executable dmode=0755 uid=1000 gid=1000
```
