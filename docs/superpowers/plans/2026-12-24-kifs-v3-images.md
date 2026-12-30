# KIFS v3 images implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build, ship and export KIFS v3 volumes as the only image format, and install them directly on a computer's first boot.

**Architecture:** Four stacked PRs. PR 1 teaches the one Rust loader (`rootfs::load_image`) to read v3 images into the in-memory tree every reader already uses. PR 2 makes the image module and disk export write v3. PR 3 unpacks an image straight into the saved computer's volume and deletes the staged copy, checked base and first-boot upgrade.

**Tech stack:** Rust (`runtime-core`, `kandelo-image-module`, `kernel`, `xtask`), TypeScript hosts, Vitest, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-24-kifs-v3-images-design.md`

**Execution:** native, in one session, as a self-paced loop. The maintainer asked for a GitHub PR stack.

## Global constraints

- PR 1 targets `develop`. PR 2 targets PR 1's branch, PR 3 targets PR 2's, and PR 4 targets PR 3's.
- Branches: `t3/streamline-shell-boot`, `t3/kifs-v3-write-images`, `t3/kifs-v3-first-boot`.
- New logic is Rust. TypeScript only for browser and Node I/O.
- Node and browser behave the same.
- Image identity is `[0; 32]`. Equal inputs give byte-equal images.
- A new saved computer has at least 1 GiB capacity (`DEFAULT_VOLUME_BLOCKS`).
- Every install checks the whole volume before publishing it. (Dropped later: an install checks the tree, and each file block is checked when it is read.)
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

**Files:** `crates/kandelo-image-module/src/lib.rs` tests; `host/src/vfs/vfs-image-transport.ts`, `host/src/kernel/driver.ts` (container assumptions); `host/test/kifs-v3-image.test.ts`; `apps/browser-demos/test/kifs-v3-image.spec.ts`; `tools/xtask/src/vfs_image_describe.rs`, `vfs_image_build.rs`, `vfs_image_build/{layout,shell}.rs`.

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

- [x] Convert every image this worktree can build. Compare descriptions, record sizes and peak memory in the PR.
- [x] Update `docs/architecture.md` (binary format, in-kernel root filesystem) and add `changelog.d` entries.
- [x] Run `scripts/check-abi-version.sh`, `cargo test -p runtime-core -p kandelo-image-module`, host type check, the new Node and browser tests, and `ci-pr-checks.py`.
- [x] Push and open the PR against `develop`.

---

## PR 2: Write KIFS v3 images

### Task 2.1: Image module writes v3

**Files:** `crates/runtime-core/src/rootfs/kifs_import.rs`, `rootfs.rs` export cursor, `crates/kandelo-image-module/src/lib.rs`, `images/vfs/lib/kandelo-image-fs.ts`.

**Produces:** `rootfs::export_volume(target: impl PositionedStorage, byte_source) -> Result<u64, Errno>` with identity 0, the image's declared capacity and the source comparison. `KandeloImageFs.saveImage()` returns v3 bytes; its signature does not change.

- [x] Tests: save, load and save again is byte-identical; a build with the old loader's image as its base gives the same tree; the comparison catches a changed block.
- [x] Implement, delete the VFSI writer from the build path, keep it only where a test needs an old image.
- [x] Commit.

### Task 2.2: Build-time checks and home directories

- [x] The image builder creates `/home`, the demo user's home and `/root` with the owners `ensureDemoHomes` uses. `check-image-layout` fails when they are missing.
- [x] Commit.

### Task 2.3: Export v3 disks

**Files:** `kifs_export.rs`, `host/src/owner/node/computer.ts`, `host/src/owner/browser/computer.ts`, import dialog.

- [x] Tests: export from a live v3 computer and from an unsaved one, boot the result on Node and in a browser. Lazy URLs become absolute as today. An old loader's container check refuses a v3 file by its magic number.
- [x] Commit.

### Task 2.4: Rebuild, check and open PR 2

- [x] Build a partial shell image, compare it with its old build by description, record sizes. (The maintainer chose partial builds and targeted tests for this stack, so no full rebuild.)
- [x] Update package cache inputs, `docs/architecture.md`, `docs-site/guide/vfs-images.md`, changelog.
- [x] Push and open the PR against PR 1's branch.

---

## PR 3: Install directly on first boot

### Task 3.1: Install operation and activation record

Done in PR 2, because a new saved computer on Node starts from the image it is given and would otherwise refuse a v3 one.

- `rootfs::copy_image(target, byte_source)` and `rootfs::install_image(volume, journal, identity)`: `KifsVolume::adopt` (both superblocks, in one transaction) and an empty journal.
- `kernel_rootfs_install_image`, and `installSavedGeneration` in `overlay-generation-selection.ts` for Node and browsers.
- No new seal version. The controls first record the image as the predecessor, as an upgrade does, so an interrupted start begins again.

PR 3 replaced the pair with one `rootfs::install_image(volume, journal, identity, byte_source)`. The volume may already hold the image's bytes, and an older image is converted into an empty one. It stays in the kernel, not in the image module.

- [x] Kernel operation and tests.
- [x] Commit.

### Task 3.2: Install worker

**Files:** `host/src/vfs/overlay-generation-selection.ts`, browser install worker under `kernel-host/`, Node equivalent.

- [x] The existing source worker already downloads, unpacks, writes and hashes in one pass, so there is no new worker. A KIFS v3 file is then moved into place, not copied, and the kernel makes a disk of it (`BrowserKernel.initFromSavedDisk`). The kernel converts an older image, because it can already read one.
- [x] Tests in three browsers: v3 image, older image, another image's digest, a damaged image, an absent disk, no space (`kifs-v3-image.spec.ts`, `saved-disk.spec.ts`, `first-start.spec.ts`). Node keeps copying from its file, as in PR 2. The composer's existing ABI check runs first and has its own tests.
- [x] Commit.

### Task 3.3: New computers use it

**Files:** `live-setup.ts`, `fixed-persistence-image.ts`, `image-composer.ts`, `persistent-profile-assets.ts`.

- [x] Apply WordPress, MariaDB, PHP-FPM and profile-asset edits through the mounted filesystem before init. Applying them twice gives the same files. The composer records its edits (`disk-edits.ts`) and the page replays them.
- [x] Start the kernel worker while the image downloads.
- [x] Interruption tests: the kernel's install stopped at every write and flush (PR 2), and the app stopped after the move, before the record and after it (`first-start.spec.ts`). The computer installs again or opens complete, from a reload or from the Library.
- [x] Delete the staged source, checked-base writer and first-boot upgrade from this path. Keep the readers that existing computers need.
- [x] Commit.

### Task 3.4: Measure, check and open PR 3

- [x] First boot and reopen, before and after, on Chromium, Firefox and WebKit. Target for the shell: under 1 s from a cached download to a mounted filesystem. Medians of five runs on the dev server, `develop` 986e1976c3 → PR 3:

  | | Chromium | Firefox | WebKit |
  |---|---|---|---|
  | Partial shell, unpacked → mounted | 0.51 → 0.13 s | 0.87 → 0.23 s | 0.59 → 0.15 s |
  | Partial shell, first start ready | 0.82 → 0.46 s | 1.20 → 0.66 s | 0.84 → 0.41 s |
  | Partial shell, reopened | 0.26 → 0.19 s | 0.50 → 0.38 s | 0.25 → 0.20 s |
  | LAMP, first page of WordPress | 11.4 → 7.9 s | 23.0 → 11.3 s | 12.6 → 8.0 s |
  | LAMP, reopened | 2.3 → 2.3 s | 4.3 → 4.4 s | 2.8 → 2.8 s |

  The partial shell is a 2.3 MB image. The full shell was not measured, because this stack used partial builds only.
- [x] The parts of `./run.sh test browser-memory` that need no full build, 24 switches between computers in each engine, existing persistence specs, and first boots of a LAMP image (three engines) and a WordPress SQLite image (Chromium).
- [x] Update `docs/persistence-durability.md`, `docs/browser-support.md`, changelog.
- [x] Push and open the PR against PR 2's branch.

---

## PR 4: Leave the disk alone

The maintainer: "I want the disk to be the authority. Why is there any page-related setup to begin with? Couldn't it all be handled at build time?" This replaces the recorded edits and `<name>.disk.json` of Task 3.3.

- [x] WordPress: one fixed `wp-config.php` and the `kandelo-url.php` plugin in the images. They take the public address from the request's `X-Forwarded-*` headers.
- [x] MariaDB: the builds already had every effect of the page's edits except the readiness page, `kandelo-ready.php`, which the LAMP manifest now installs.
- [x] PHP-FPM's pool size: `KANDELO_PREFORK_WORKERS` in init's environment at each boot, 6 in the image.
- [x] Demo data: deferred files with a web address, a size and a SHA-256. The page still installs a profile's `assets` for images from elsewhere, after the disk is mounted and at any boot.
- [x] The kernel decides from the activation controls whether an install finished (`install_unfinished`). The page removes an unfinished disk and installs again, and never removes any other.
- [x] The page reads the machine from the mounted disk. `computer.json` keeps the addresses of on-demand files, which decide nothing about the disk.
- [x] Tests in three browsers: `first-start.spec.ts`, `saved-disk.spec.ts`, `kifs-v3-image.spec.ts`, `partial-image.spec.ts`, `saved-web-computer.spec.ts` (first pages of WordPress on SQLite and MariaDB and of the web stack), and `demo-web-data.spec.ts` (Doom and Quake).
