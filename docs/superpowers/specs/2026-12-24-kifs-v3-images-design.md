# KIFS v3 as the only image format — design

Date: 2026-12-24
Status: approved 2026-12-24

## Why

KIFS v3 arrived for saved disks only (#1838). Kandelo still builds and
ships every image in the older KIFS v1/v2 layout, inside a VFSI
container. A new saved computer therefore converts its own image on first
boot. It writes the filesystem to browser storage three times:

1. the unpacked download;
2. a checked copy, after the page's own edits;
3. the KIFS v3 volume, which is the only one it runs from.

It also mounts copy 2 with an old-format journal, then "upgrades" and
retires that journal moments later. In the reported boot this was most of
2.67 s.

## Outcome

- Kandelo builds, ships and exports one image format: a KIFS v3 volume.
- First boot unpacks the image straight into the computer's volume, checks
  it once and mounts it.
- The old formats are only ever read, and only to convert them.

## Evidence so far

One shell image (27.4 MB, 32,205 entries), converted natively on macOS by
a scratch program that calls `rootfs::stage_kifs_v3`:

| | Today | KIFS v3 |
|---|---|---|
| Unpacked | 27,435,299 bytes | 11,692,032 bytes |
| Download (zstd 19) | 1,388,739 bytes | 1,555,108 bytes (+12%) |
| Unpack with `fzstd` in Node (median of 7) | 73 ms | 38 ms |

- Two conversions of the same image gave identical bytes.
- Converting and comparing took about 85 ms. That work moves to the build.
- Checking a whole finished volume took about 8 ms, and mounting it under
  1 ms, both from memory.

Not measured: any browser, any other image, or OPFS write time.

## Design

### Image file

A `.kandelo-disk` file becomes a zstd-compressed KIFS v3 volume. There is
no container around it. The volume already has records for image metadata,
deferred files and archives.

Readers tell the formats apart by magic number and version. The builder
writes a fixed identity, so equal inputs give equal files. Image capacity
stays what the image declares.

### Building and editing images

The image module writes its tree with the existing `KifsVolumeBuilder`.
The source comparison that runs at first boot today runs here instead.
Images built on top of another image need to load v3, so the module gains
a loader that reads a v3 volume into the same in-memory tree it edits now.

The build also takes over work the page does for every image: creating
the home directories. An image that lacks them fails its layout check.

### Boots that save nothing

Node, test pages and unsaved browser boots use the same new loader. They
keep today's behavior: the image is a read-only base and changes stay in
kernel memory. Mounting v3 writable from memory was considered and
rejected, because each write appends to the volume and would grow memory.

### First boot of a saved computer

One worker does the following, in Rust apart from the browser's file and
network calls:

1. Unpack the download into the new volume file, hashing as it goes.
   Refuse it if it does not match the expected digest, when there is one.
2. Refuse an image built for another kernel ABI.
3. Check the whole volume: every checksum, the tree's order and links,
   and its space accounting.
4. Write this computer's identity and capacity (at least 1 GiB) into both
   superblocks. Nothing else in the volume changes.
5. Create the empty journal, flush, and publish the activation record.

The page reads the machine description from the volume, starts the kernel
and mounts it. The kernel worker can start and compile during step 1.

Step 3 runs for every image, including ours. `?vfs=` links and imported
files are untrusted, a checksum does not prove who made a file, and we do
not have signing. Until now the conversion rebuilt the tree and so
filtered damaged structure as a side effect.

### Edits that depend on the browser or site

WordPress addresses, the PHP-FPM worker count and profile assets cannot
be fixed at build time. They are applied through the mounted filesystem
before any guest program starts, as profile assets already are when a
saved computer changes profile. A computer counts as initialized only
after they succeed.

### Activation record

Today's record must name a predecessor. A new seal version names the
source image's digest instead. It has no predecessor to retire and no
checked base to keep. Older builds of Kandelo refuse the new version,
which is the correct result.

### Interrupted first boot

Until the computer is marked initialized, it holds nothing of the user's.
A retry deletes the unfinished volume and installs again. Once it is
initialized, any missing or damaged file is an error and nothing is
reinstalled automatically.

### Older disks

- **Saved computers in the old format** keep today's upgrade code.
- **Saved computers already on v3** open as they do now.
- **Old `.kandelo-disk`, `.vfs` and `.vfs.zst` files**, from an import or a
  link, are converted straight into the new volume at step 1. They then
  follow the same steps as a v3 image.

Removing the old readers is a separate decision for the maintainer.

### Boot log

Each step logs one line when it finishes. Progress updates only move the
progress bar. A new computer's setup is not called an upgrade.

## Order of work

1. **Read v3 images** everywhere: kernel, image module, Node and browser.
   The boot-log change goes here too, because it helps immediately.
2. **Write v3 images.** Every image is rebuilt, and disk export writes v3.
3. **Install directly on first boot,** then delete the staged copy, checked
   base and first-boot "upgrade" from the new-computer path.

Each step is its own PR and works alone. The speedup arrives with step 3.

The duplicate export plan (about 270 ms in Node) is not fixed separately.
Its only app caller is the code that step 3 deletes.

## Risks

- **Export compatibility.** After step 2, an older Kandelo deployment
  cannot open a newly exported disk. It must refuse it with a clear error.
- **Tree loader memory.** Reading v3 into the in-memory tree must not raise
  peak memory for the largest image. Step 1 measures this.
- **Overlap.** Open PR #1758 also changes how images reach a computer, in the
  Library store. The two need a check against each other before step 3.
- **ABI.** The new seal and kernel entry points need a
  `HOST_ADAPTER_VERSION` bump. Programs are unaffected.

## Validation

- Round trip: old image to v3 and back to a full tree comparison, for
  every shipped image, on Node and in all three browsers.
- Damage: flipped bytes, cut-off files, wrong order, link cycles and false
  accounting, each with valid checksums, are refused before publication.
- Interruption: stop first boot after every write and flush, then reopen.
- Existing saved computers, both formats, still open with their data.
- WordPress and LAMP serve pages with the right address on first boot.
- Memory: `./run.sh test browser-memory`.
- Speed: first boot and reopen, before and after, on Chromium, Firefox and
  WebKit. Target for the shell: under 1 s to a mounted filesystem, from a
  cached download, on the machine that produced the 2.67 s log.
