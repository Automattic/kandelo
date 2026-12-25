# KIFS v3 images implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build, ship and export KIFS v3 volumes as the only image format, and install them directly on a computer's first boot.

**Architecture:** Three stacked PRs. PR 1 teaches the one Rust loader (`rootfs::load_image`) to read v3 images into the in-memory tree every reader already uses. PR 2 makes the image module and disk export write v3. PR 3 unpacks an image straight into the saved computer's volume and deletes the staged copy, checked base and first-boot upgrade.

**Tech stack:** Rust (`runtime-core`, `kandelo-image-module`, `kernel`, `xtask`), TypeScript hosts, Vitest, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-24-kifs-v3-images-design.md`

**Execution:** native, in one session, as a self-paced loop. The maintainer asked for a GitHub PR stack.

## Global constraints

- PR 1 targets `develop`. PR 2 targets PR 1's branch, PR 3 targets PR 2's.
- Branches: `t3/streamline-shell-boot`, `t3/kifs-v3-write-images`, `t3/kifs-v3-first-boot`.
- New logic is Rust. TypeScript only for browser and Node I/O.
- Node and browser behave the same.
- Image identity is `[0; 32]`. Equal inputs give byte-equal images.
- A new saved computer has at least 1 GiB capacity (`DEFAULT_VOLUME_BLOCKS`).
- Every install checks the whole volume before publishing it.
- Existing saved computers, v1/v2 and v3, keep opening.
- Old image files stay readable. Removing that is a maintainer decision.
- Any kernel-host change bumps `HOST_ADAPTER_VERSION` and `abi/snapshot.json`.
- No AI credit in commits or PR text.

## Review focus

1. A `?vfs=` image with valid checksums but a hostile tree (directory cycle, wrong link count, entry naming a missing inode): refused, never a hang. Task 1.2.
2. A v3 image built for another kernel ABI: refused with `EPROTO`, like an old one. Task 1.1.
3. The tab closes during first boot, at any write: the next open installs again. Task 3.3.
4. Storage fills during install: a clear quota error, and no half-made computer in the Library. Task 3.3.
5. An older Kandelo opens a v3 disk: a clear refusal. Task 2.3.

---

## PR 1: Read KIFS v3 images

### Task 1.1: Load a v3 image into the in-memory tree

**Files:** create `crates/runtime-core/src/rootfs/kifs_image.rs`; modify `crates/runtime-core/src/rootfs.rs` (`ImageGeometry`, `load_image_inner`, `ImageReadCursor`, `with_image_file_allocations`, `image_ino`); tests in `rootfs.rs`.

**Produces:**
- `kifs_image::is_volume(source: &impl BlockSource) -> Result<bool, Errno>`: magic is KIFS and the revision is a v3 one.
- `kifs_image::load(...) -> Result<usize, Errno>`: same contract as `load_image_inner`.
- `ImageGeometry.body: ImageBody`, `enum ImageBody { Container { fs_offset, fs_len, geometry }, Volume(KifsVolumeRoot) }`.
- `KifsVolume::root(&self) -> KifsVolumeRoot` (`Copy`) and `KifsVolume::from_root(storage, root) -> Self`, so later reads skip the superblocks.

- [x] Test `a_v3_image_loads_the_tree_its_source_image_describes`: load the described tiny image and the lazy-archive image, stage each to v3 with identity 0, `reset()`, load the v3 bytes. Same entry count; `trial_mount` of the staged volume against the loaded tree succeeds.
- [x] Test `restaging_a_loaded_v3_image_is_byte_identical`.
- [x] Test `a_v3_image_serves_sparse_and_dense_file_reads`: holes read as zero, `st_blocks` counts data blocks as a saved KIFS v3 computer does (the old image also counted its index blocks).
- [x] Test `a_v3_image_for_another_abi_is_refused` with `EPROTO`.
- [x] Run and see them fail: `scripts/dev-shell.sh cargo test -p runtime-core --target <host> --lib v3_image`
- [x] Implement. The loader keeps seconds and nanoseconds, the image's inode watermark, deferred files, archives, metadata and capacity. It applies `demote_unverifiable_setid` and `seal::verify_cohorts` as the old path does.
- [x] Run the four tests, then all of `cargo test -p runtime-core --lib`.
- [x] Commit `VFS: Load KIFS v3 images into the image tree`.

### Task 1.2: Refuse damaged and hostile v3 images

**Files:** `kifs_image.rs`, tests in `rootfs.rs`.

- [x] Test `hostile_v3_images_are_refused`, one case each, all with valid checksums: directory reached by two names; directory cycle; entry naming a missing inode; link count too high and too low; unreachable inode; orphan marker; unknown attribute; file with more blocks than its size; deferred file that also has blocks; false space accounting. Each gives an error and leaves no tree loaded.
- [x] Test `damaged_v3_images_are_refused`: flip one byte in each kind of page and in file data; truncate. Each is an error.
- [x] Implement by calling `KifsVolume::verify` before the walk and checking the counts during it.
- [x] Commit `VFS: Refuse KIFS v3 images with inconsistent trees`.

### Task 1.3: Read v3 images on every host

**Files:** `crates/kandelo-image-module/src/lib.rs` tests; `host/src/vfs/vfs-image-transport.ts`, `host/src/kernel-worker.ts` (container assumptions); `host/test/kifs-v3-image.test.ts`; `apps/browser-demos/test/kifs-v3-image.spec.ts`; `tools/xtask/src/vfs_image_describe.rs`, `vfs_image_build.rs`, `vfs_image_build/{layout,shell}.rs`.

**Produces:** `cargo xtask vfs-image-convert <in> <out>`: writes any image as a zstd v3 image. PR 2 uses it to compare builds.

- [x] Module test: `sm_load_image` accepts a v3 image, edits it and saves it.
- [x] Add the xtask command and move the xtask inspectors to a reader that accepts both formats. Test: describing an image and its v3 conversion gives the same description.
- [x] Node test: boot a converted rootfs image, run a program, read an archive member, write a file, export the disk.
- [x] Browser spec: boot the same image in Chromium, Firefox and WebKit.
- [x] Commit `Images: Read KIFS v3 images in builders, Node and browsers`.

### Task 1.4: One boot-log line per finished step

**Files:** create `apps/browser-demos/pages/kandelo/kernel-host/image-progress-log.ts` and its `.test.ts`; modify `live-setup.ts:1715-1745`.

**Produces:** `createImageProgressLog(push: (entry: DmesgEntry) => void, label: string): (report: VfsImageProgressReport) => void`.

- [x] Test: 400 download and decompression updates produce one entry when each stream starts, one when it completes or fails, and the machine progress bar still receives every update.
- [x] Implement and run the unit test.
- [x] Commit `Browser: Log each image step once at boot`.

### Task 1.5: Check and open PR 1

- [ ] Convert every image this worktree can build. Compare descriptions, record sizes and peak memory in the PR.
- [ ] Update `docs/architecture.md` (binary format, in-kernel root filesystem) and add `changelog.d` entries.
- [ ] Run `scripts/check-abi-version.sh`, `cargo test -p runtime-core -p kandelo-image-module`, host type check, the new Node and browser tests, and `ci-pr-checks.py`.
- [ ] Push and open the PR against `develop`.

---

## PR 2: Write KIFS v3 images

### Task 2.1: Image module writes v3

**Files:** `crates/runtime-core/src/rootfs/kifs_import.rs`, `rootfs.rs` export cursor, `crates/kandelo-image-module/src/lib.rs`, `images/vfs/lib/kandelo-image-fs.ts`.

**Produces:** `rootfs::export_volume(target: impl PositionedStorage, byte_source) -> Result<u64, Errno>` with identity 0, the image's declared capacity and the source comparison. `KandeloImageFs.saveImage()` returns v3 bytes; its signature does not change.

- [ ] Tests: save, load and save again is byte-identical; a build with the old loader's image as its base gives the same tree; the comparison catches a changed block.
- [ ] Implement, delete the VFSI writer from the build path, keep it only where a test needs an old image.
- [ ] Commit.

### Task 2.2: Build-time checks and home directories

- [ ] The image builder creates `/home`, the demo user's home and `/root` with the owners `ensureDemoHomes` uses. `check-image-layout` fails when they are missing.
- [ ] Commit.

### Task 2.3: Export v3 disks

**Files:** `kifs_export.rs`, `host/src/node-kernel-host.ts`, `host/src/browser-kernel-host.ts`, import dialog.

- [ ] Tests: export from a live v3 computer and from an unsaved one, boot the result on Node and in a browser. Lazy URLs become absolute as today. An old loader's container check refuses a v3 file by its magic number.
- [ ] Commit.

### Task 2.4: Rebuild, check and open PR 2

- [ ] Rebuild the images, compare each with its old build by description, record sizes.
- [ ] Update package cache inputs, `docs/architecture.md`, `docs-site/guide/vfs-images.md`, changelog.
- [ ] Push and open the PR against PR 1's branch.

---

## PR 3: Install directly on first boot

### Task 3.1: Install operation and activation record

**Files:** `crates/runtime-core/src/kifs_v3.rs`, `rootfs/kifs_image.rs`, `overlay_activation/kifs_generation.rs`, `crates/kandelo-image-module/src/lib.rs`, `crates/shared/src/lib.rs`.

**Produces:**
- `KifsVolume::adopt(storage, identity: [u8; 32], capacity_blocks: u64) -> Result<Self, Errno>`: rewrites both superblocks.
- Seal version 6, `INSTALLED_FROM_IMAGE`: generation 1, slot 0, journal required, binds the source image's SHA-256. No predecessor.
- `kifs_image::install(target, journal, source_digest, nonce) -> Result<ActivationRecord, Errno>`: full check, ABI check, adopt, create journal.
- `kifs_image::convert(source, target)`: old image to v3.

- [ ] Tests: adopt changes only the superblock areas; a changed seal byte or a different volume is refused; a seal-6 computer compacts and reopens; an interrupted adopt is not a valid volume for the new identity.
- [ ] Commit.

### Task 3.2: Install worker

**Files:** `host/src/vfs/overlay-generation-selection.ts`, browser install worker under `kernel-host/`, Node equivalent.

- [ ] Download, unpack and write in one worker. Hash while writing. Convert old formats in the same worker.
- [ ] Tests on Node and in three browsers: v3 image, old image, wrong digest, wrong ABI, no space.
- [ ] Commit.

### Task 3.3: New computers use it

**Files:** `live-setup.ts`, `fixed-persistence-image.ts`, `image-composer.ts`, `persistent-profile-assets.ts`.

- [ ] Apply WordPress, MariaDB, PHP-FPM and profile-asset edits through the mounted filesystem before init. Applying them twice gives the same files.
- [ ] Start the kernel worker while the image downloads.
- [ ] Interruption test: stop at every write and flush, then reopen; the computer installs again or opens complete.
- [ ] Delete the staged source, checked-base writer and first-boot upgrade from this path. Keep the readers that existing computers need.
- [ ] Commit.

### Task 3.4: Measure, check and open PR 3

- [ ] First boot and reopen, before and after, on Chromium, Firefox and WebKit. Target for the shell: under 1 s from a cached download to a mounted filesystem.
- [ ] `./run.sh test browser-memory`, existing persistence specs, WordPress and LAMP first boot.
- [ ] Update `docs/persistence-durability.md`, `docs/browser-support.md`, changelog.
- [ ] Push and open the PR against PR 2's branch.
