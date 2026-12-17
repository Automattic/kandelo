# mkrootfs

TypeScript helpers that image composition scripts still import while they move
to Rust: the declaration types in `manifest.ts`, archive and overlay checks in
`validate.ts`, and lazy archive and lazy file registration in `lazy-archive.ts`
and `lazy-file.ts`. Nothing here parses a manifest:

- build an image with `cargo xtask vfs-image build`;
- read a manifest's declarations with `cargo xtask vfs-image entries --json`,
  or from TypeScript through `images/vfs/lib/manifest-entries.ts`;
- inspect, extract and patch images with `cargo xtask vfs-image describe`,
  `extract` and `add`.

See `docs-site/guide/vfs-images.md`. Type-check with `npm ci && npm run typecheck`.

## ZIP archive ingestion

Every manifest node path must be a canonical absolute POSIX path. The parsers
reject repeated separators plus `.` and `..` components instead of allowing
the image writer to resolve a spelling that validation did not inspect.

`archive` manifest entries accept canonical relative POSIX member paths. The image
builder rejects absolute paths, backslashes, NUL bytes, empty components, and
`.` or `..` components rather than normalizing archive input into a different
VFS path. The `base` mount point must likewise be a canonical absolute POSIX
path. The builders also reject file-type collisions and members nested below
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
