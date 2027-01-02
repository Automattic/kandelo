# Kandelo filesystem layout

The Kandelo guest filesystem layout follows the placement rules in the
[Filesystem Hierarchy Standard 3.0](https://specifications.freedesktop.org/fhs/latest/).
Minimal products and test images install the directories and commands they
use. The general-purpose layout and known gaps are documented below.

## Installed paths

| Location | Kandelo use |
|---|---|
| `/bin` | Essential shell and user utilities needed for boot and recovery, including `dmesg` and a standalone `kill` |
| `/boot` | Empty in guest images because the embedding host loads the kernel |
| `/sbin` | Boot and recovery administration, including dinit and kandelo-init |
| `/lib` | Libraries required by essential programs, if any; static WebAssembly programs need no invented dynamic loader |
| `/usr/bin` | Ordinary user commands, language runtimes, development tools, public Kandelo commands and game launchers |
| `/usr/sbin` | Service daemons and nonessential administration, such as mariadbd, redis-server and php-fpm |
| `/usr/libexec` | Private executable helpers; game engines, upstream Cargo and the Rust compiler behind their SDK entry points, and the service control helper |
| `/usr/include` | Headers of the C library, libc++ and the SDK's graphics libraries, which the guest compiler searches as system headers |
| `/usr/lib` | Libraries, including the C library, libc++, the graphics libraries and their startup objects; runtime modules, npm, Erlang and the private Qt installation tree |
| `/usr/lib/go` | Go installation root. `/usr/bin/go` links to its command so Go can discover the matching tools and source tree relative to its executable. |
| `/usr/lib/kandelo/wasm32-kandelo` | Guest SDK glue and cross-compilation configuration. The guest SDK's wasm32 sysroot is `/usr` itself: its headers are in `/usr/include` and its libraries in `/usr/lib`, where build systems look for a Unix system's own |
| `/usr/lib/kandelo/fortran` | Target-specific Flang runtime archive and intrinsic modules used by the guest Fortran compiler |
| `/usr/lib/zig` | Standard library of the optional guest Zig compiler; `/usr/bin/zig` finds it relative to its executable |
| `/usr/lib/swift`, `/usr/lib/swift_static`, `/usr/share/swift` | Modules, static runtime and target arguments of the optional guest Swift compiler (`/usr/bin/swift-frontend`) |
| `/usr/include/d`, `/usr/lib/d` | Imports and runtime archives of the optional guest D compiler (`/usr/bin/ldc2`, `/usr/bin/dub`) |
| `/usr/lib/rustlib` | Matching target specification, prebuilt standard library and profiler runtime for the guest Rust compiler |
| `/usr/share/kandelo/rust-sdk` | The experimental Rust SDK's static build-component identity manifest |
| `/usr/share` | Architecture-independent application data, manuals, terminfo, licenses and demo catalogs |
| `/usr/local` | Local administrator additions; shipped images may create empty directories but install no files here |
| `/etc` | Computer configuration, accounts, service definitions and Kandelo demo metadata. The shell installs `/etc/man.conf` for system and local manuals. |
| `/srv/www` | Site content served by the computer, including its editable demo sites |
| `/var/lib` | Persistent application state, including `/var/lib/mysql` and `/var/lib/redis` |
| `/var/lib/kandelo-tests` | Writable upstream test work trees for SQLite, PHP and MariaDB, plus conformance runner fixtures |
| `/var/games` | Mutable game data: NetHack state, imported DOOM WADs, extracted Quake data and downloaded or uploaded ScummVM games |
| `/var/log` | Logs; MariaDB logs use `/var/log/mysql` |
| `/var/cache` | Regenerable application caches |
| `/run` | Boot-lifetime state, sockets and PID files; `/var/run` links here and `/var/lock` links to `/run/lock` |
| `/run/kandelo-services/dinitctl` | Dinit control socket in a root-owned directory with mode 0700 |
| `/run/user/1000` | Private, maker-owned runtime directory with mode 0700 for desktop session sockets |
| `/run/kandelo/profile` | The demo profile this boot runs (its id and a newline), written by the browser session so guest programs can read their profile's metadata in `/etc/kandelo/demo.json`; file 0644, absent on the Node host |
| `/run/kandelo/hosts-connected` | The computers of the session and their addresses, in the form of `/etc/hosts`; root-owned directory 0755 and file 0644, replaced as a whole by the kernel |
| `/tmp`, `/var/tmp` | Temporary files, with mode 1777; MariaDB's private temporary directory is `/var/tmp/mysql` |
| `/home/maker`, `/root` | User and administrator homes |
| `/dev`, `/proc` | Kernel-provided devices and process information; no fake on-disk substitutes |
| `/media`, `/mnt`, `/opt`, `/srv` | Standard locations for removable media, temporary mounts, optional add-ons and service data |

Rows for the optional guest compilers (Flang, Zig, Swift and D) describe
paths only images built with them carry: each is a lazy archive mounted at
`/usr`, added to a partial shell by name or to a full build with
`--with-package` (see
[Optional shell packages](package-management.md#optional-shell-packages)).

## Decisions and references

Core images share the rootfs account and privilege foundation: `maker` belongs
to `wheel`, and `/etc/sudoers` grants that group password-authenticated sudo.
Service builders preserve inherited account databases and supplementary groups;
fresh images use the rootfs account files instead of independent account lists.
The shared maker Bash prompt uses `\u@\h:\W\$ ` so the user, current hostname,
and directory basename are expanded when the prompt is displayed.

Kandelo retains separate `/bin` and `/usr/bin` directories and installs each
command once. The FHS distinction is about purpose, not whether a command
was built from a package. The coreutils multicall implementation lives at
`/bin/coreutils`; applets link to it from their one appropriate directory.
`chroot` is administrative and lives in `/usr/sbin`. Semantic aliases such
as `awk`, `vi`, `bunzip2`, `mysql` and `/bin/sh` remain; they are different
command names, not duplicate installations of the same name.

An alias may be a link only if the program does what that name says when it
is started under it. Check its source or run it: coreutils, xz and bzip2 act
on their name, while GNU gzip and grep ignore it. Where upstream installs a
script or a separate program under the name, install that: `gunzip` and
`zcat` are gzip's scripts, and `funzip` is Info-ZIP's own program.
`host/test/command-names.test.ts` runs such names on real data.

The Node runtime is installed once as `/usr/bin/spidermonkey-node`.
`/usr/bin/node` is a relative symlink to `spidermonkey-node`, so standard Node
shebangs and npm commands keep working while the executable names its engine.
The interpreter downloads as `spidermonkey-node.wasm.zst`. Node’s native
helpers and npm download separately.

The installed `more`, `ed`, `tar`, `gzip`, `gunzip` and `zcat` commands use
`/bin` as specified by FHS sections 3.4.2–3.4.3. Minimal images may omit
them; omission does not justify a second location in images that provide them.

The general-purpose images provide the standard directory skeleton, including
`/etc/opt`, the administrator's `/usr/local` directories, and the standard
`/var` directories. Known essential command gaps include `su`, `mount`,
`umount` and `shutdown`. Guest mount management and computer shutdown
depend on [platform capabilities](posix-status.md). The image checker treats
kernel-mounted `/dev` as a runtime path.

[Debian policy](https://www.debian.org/doc/debian-policy/ch-opersys.html)
is useful for reserving `/usr/local` and separating configuration from state.
Debian permits `/var/www` as an exception to the FHS; Kandelo instead uses
the standard's `/srv` location for served site content. Debian's merged-usr
layout is not Kandelo's layout.

[FreeBSD hier(7)](https://man.freebsd.org/cgi/man.cgi?query=hier&sektion=7&format=html)
provides useful examples of essential tools and private helpers. FreeBSD's
ports use `/usr/local`; Kandelo's own distribution packages belong under
`/usr`, leaving `/usr/local` to the administrator. Neither reference defines
Kandelo's ABI, package system or supported operating-system semantics.

Private service readiness helpers live below `/usr/libexec`, as in
`/usr/libexec/kandelo/mariadb-ready`. Image builds install them, with the
MariaDB directories and their owners. The browser changes neither.

Public game launchers live in `/usr/bin`; their private engines live in
`/usr/libexec`. This avoids two different programs named `scummvm`, `fbdoom`
or `quake` relying on PATH precedence between `/usr/local/bin` and `/usr/bin`.

The shell's `/usr/bin/kandelo-page-terminal` publishes a terminal request to
the computer's page. SFWBar's `/usr/bin/kandelo-terminal` launches native Foot
in its Wayland session. Their distinct names preserve package ownership:
the base page publisher must not overwrite an optional desktop helper.

`dos-play` keeps downloaded games, their license files and mutable DOS files
in the invoking user's `$XDG_DATA_HOME/dos-play`, defaulting to
`$HOME/.local/share/dos-play`. These are per-user game installations rather
than shared system data. DOSBox Pure's ZIP write overlays use the adjacent
`dosbox-pure/saves` directory. Static catalogs and license notices belong
under `/usr/share/dos-play`; neither command writes to `/usr`.

The base shell's shared game importer stores complete bundles, original ZIPs,
unpacked files and detection configurations under
`$XDG_DATA_HOME/kandelo/game-imports` (default
`$HOME/.local/share/kandelo/game-imports`). `/usr/bin/game-play` is the public
launcher; its guest Python helper and exchange handler live in
`/usr/libexec/kandelo`. Raw-ROM-only imports retain `~/roms`.

Image builders validate common layout errors before saving products. The
base-rootfs build also audits its artifact before stamping success. For a
manual audit, run under the repository dev shell:

```sh
cargo xtask vfs-image check-layout --general-purpose IMAGE.kandelo-disk
```

The rule is `layout_violations` in `crates/runtime-core/src/image_policy.rs`.
The xtask runs it over image files, `xtask vfs-image build-shell` runs it
over every shell it composes, and the image module runs it for Node and
browser code that composes an image (`assertKandeloFilesystemLayout`).
Product recipes that also check demo and activity metadata run
`scripts/check-image-layout.ts`, which applies the same rule through the
image module before the browser's metadata validators.
`--general-purpose` checks the directory skeleton and supported
essential commands in the base rootfs, shell, and build image. The default
mode covers minimal products and test fixtures. Both check duplicate command
locations, shipped files under `/usr/local`, world-writable directories in
`/usr`, retired paths such as `/usr/etc`, and Dinit's socket directory. An
image with a `/etc/kandelo/demo.json`, which the browser app can start, also
needs `/home`, `/home/maker` and `/root` with their owners and modes. The
audit inspects lazy paths without fetching file contents.
The product manifest checker also validates the Dinit boot arguments.
A placement review still needs to verify that applications can use `/usr`
read-only. Rebuild affected products to apply image path changes.

The default mounts keep `/var/log` and `/var/tmp` on the root image and its
persistent overlay. `/tmp` and `/run` are scratch filesystems; a host may
serve `/tmp` from a filesystem it mounts there instead (see "Building in /tmp" in the
[SDK guide](sdk-guide.md#building-in-tmp)). At boot the
kernel copies the image's directory layout and uid/gid/mode beneath `/run`
into its fresh scratch filesystem; files, sockets and symlinks are omitted.
This preserves user and service runtime directories without restoring stale
PID files. Image inspection and composition do not perform boot initialization.
The kernel also supplies `/run/kandelo` for OS-managed runtime state and
the private `/run/kandelo-services` directory so saved service images can
boot even if they predate that manifest entry. Connected-computer names
in `/run/kandelo` expire with the network session and boot. Administrators
can override names in `/etc/hosts`. The libc lookup order is covered in
the [worker publication contract](architecture.md).
Guest-build input mounts must use canonical paths outside scratch filesystems.
The build runner rejects `/tmp`, `/run`, and the standard `/var/run` and
`/var/lock` aliases, including their descendants, because guest path resolution
would hide those host-backed inputs beneath scratch storage, or, for an input
at exactly `/tmp`, give the computer a read-only `/tmp`. This validation
does not resolve arbitrary symlinks in custom images.

SDK-prepared shared-memory implementations live in `/usr/libexec/kandelo/memory-group/<source-sha256>/program.wasm`. Producers declare these through normal package output settings; images install their lazy archives without a guest catalog. Ordinary command paths retain their original executable identities; explicitly opted-in execution binds a compatible implementation through retained descriptors.

A library side module that programs open by name at run time is installed in `/usr/lib` under the name the library declares in `[[side_modules]]`, which is its upstream soname (`/usr/lib/libudev.so.1`, which SDL opens), with its grouped variant at `/usr/libexec/kandelo/memory-group/<sha256 of the library>/program.wasm`; both are lazy files, fetched on first read. An image carries one when a package that its programs are built from lists the library in `runtime_libraries` (see "Run-time side modules" in [package management](package-management.md)). `dlopen` finds it there through the default library search path.

## Image content manifests

An image manifest is a whitespace-delimited file with one declaration per
line. Kandelo's source image manifests use the `.kandelo-manifest` extension.
Blank lines and comments beginning with `#` after whitespace are ignored.
Guest paths are canonical absolute POSIX paths. The following lines declare
a directory, a file, a symlink and two devices.

```text
/path d 0755 0 0
/path f 0644 src=repo/path/to/file
/path l 0777 target=/other/path
/path c 0600 major=1 minor=3
/path b 0600 major=8 minor=0
```

Modes are octal. Decimal UID and GID are optional and default to zero.
A regular file without `src=` or `artifact=` comes from the source tree at
its guest path. `src=` on a file names a repository-relative source.
`artifact=` names a built output that the builder resolves using its
`package=` owner. `artifact_src=` can specify a canonical path inside the
producer's staged output when it differs from the artifact name. Product
manifests can use `artifact=` on a directory to install a staged tree at that
guest path. They validate expanded tree members against the fragment before
writing them. For example, a recipe can bind `runtime` to a staged directory.

```text
/usr/share/tool d 0755 artifact=runtime artifact_src=share/tool package=tool
```

For Rust image builds, pass `--artifact runtime=/path/to/staged-runtime` to
bind that name. The same binding can supply regular files from the tree with
`artifact_src=`. Tree members default to 0755 for directories and 0644 for
files. `tree_modes=preserve-executable` also gives executable files mode
0755, and `tree_modes=preserve` keeps the staged permission bits. Set
`tree_symlinks=preserve` to copy links or `tree_symlinks=dereference` to
follow links inside the bound artifact. The default rejects symlinks.
`tree_exclude=` takes a comma-separated list of paths relative to the staged
tree and suffixes such as `*.o`. A path ending in `/` keeps the directory
and excludes its contents. An exact path excludes that entry and its subtree.

```text
/usr/bin/tool f 0755 artifact=programs/wasm32/tool.wasm lazy_url=kandelo-lazy:programs/wasm32/tool.wasm package=tool
/usr/bin/tool-alias l 0777 target=/usr/bin/tool package=tool
archive url=programs/tool-data.zip base=/usr fmode=0644 dmode=0755 package=tool
lazy-archive url=kandelo-lazy:programs/wasm32/tool.zip base=/usr package=tool
```

`lazy_url=` records the address fetched at runtime. With `artifact=`, the
builder calculates the size and SHA-256 from the artifact. Generated
fragments may carry `lazy_size=` and `lazy_sha256=` in place of `artifact=`
when the resolver has already calculated them. Keep aliases as ordinary
symlink lines with the same package owner as the program.

`archive` expands its ZIP at build time. It defaults to file mode 0644 and
directory mode 0755. `fmode_policy=preserve-executable` adds the trusted Unix
execute bits to `fmode=`, and `fmode_policy=preserve` keeps the ZIP's file
mode. `lazy-archive` indexes the built ZIP and records its exact byte size
and SHA-256 for verified first-use loading on Node.js and in the browser.
ZIP modes are preserved by default for deferred archives. Use `fmode=`,
`dmode=`, `uid=`, or `gid=` to override the defaults for newly installed
members. Both forms accept `base=` as the mount prefix, which defaults to
`/`. Every archive must contain at least one file or symlink. In a lazy
archive, each regular file is deferred: opening any of them fetches and
verifies the whole archive. Directories and symlinks are written into the
image, so following a symlink opens its target, which loads lazily if
deferred. `format=zstd` declares a standalone compressed file with a `.zst`
address; `member=` names the file it decompresses to, relative to `base=`. The builder looks up a lazy archive by `src=` when
specified, or by its address with the `kandelo-lazy:` prefix removed.

The builder takes ZIP members as written rather than normalizing them into
another guest path. Each member name must be valid UTF-8 and a canonical
relative POSIX path: no leading `/`, backslash, NUL, empty component, `.` or
`..`. Unix ZIP symlinks become guest symlinks whose target must be non-empty
UTF-8 without NUL. The target is kept verbatim, so a relative target such as
`../../shared/curl` resolves as it would on any POSIX system.
`fmode_policy=preserve-executable` takes only the execute bits, and only from
entries a Unix host wrote; the ZIP's read, write, set-ID and sticky bits stay
out. Keep the default fixed `fmode=` for an archive you do not trust.

`cargo xtask vfs-image build` accepts repeatable `--manifest-fragment` arguments in
declaration order. It checks duplicate node paths and collisions across
fragment boundaries, including conflicts with archive members and descendants
of files or symlinks. An explicit file with `src=` may override an eager
archive file, with an audit message. Shared directories can be supplied by
several archives. For an overlay on an existing image, supported shell
entries use `replaces=` to name inherited paths they supersede. Those paths
must belong to the replacement entry. An archive can also replace a file with a
directory, and an empty directory with a symlink. Use `replaces_archive=kandelo-lazy:<address>`
on an eager archive to supersede matching entries from that deferred archive.
The overlay must replace the whole inherited archive. `id=` gives an entry a stable name for
builder lookups, and `package=` controls whether the same entry is installed
in a partial shell. A node can also specify `requires=package-a,package-b`
when it needs those packages as well as its owner.

The native builder accepts `remove /path [package=<owner>]` in an overlay.
It requires a resident file or symlink at that path in the base image. A
removal declaration collides with other declarations of the same path.

`cargo xtask vfs-image lay-out-kegs --out DIR FORMULA...` makes such archives from
installed Homebrew formulae and prints their `lazy-archive` lines. Homebrew keeps
each formula's files in a directory of its own, its keg, and links them into
`/usr/local`. In an image's base system they are ordinary files instead: a keg's
`bin/git` is `/usr/bin/git`, its configuration is in `/etc` and its data in
`/var`. `--private` names a formula that Homebrew doesn't link, because its files
would hide another's; its files go in `/usr/lib/<formula>-<major version>`, such
as `/usr/lib/llvm-23`. `--setuid /usr/bin/sudo` makes that program run as root, a
permission that Homebrew removes from a keg's files; the program is then a file of
its own beside the archive. `--without /etc/sudoers` leaves out a file that the
image has its own version of. Programs record the paths they were built with, so
the command changes those in the files too. In a binary file a string keeps its
length, with extra slashes in the path: `/usr///////share/tool`. An archive
depends only on its keg, on the formulae that one needs and on these options, so
every image that has a formula in the same way has the same archive.

Use `copy /target image=<artifact> src=/source type=f package=<owner>`
to copy a resident regular file from another disk, or `type=d` to copy
a directory tree. Bind the exact component disk with `--artifact`. Copies
keep the component's modes, ownership, and symlink targets. List any
destination files the copy replaces using `replaces=`.
Use `replace-archive kandelo-lazy:<address> [package=<owner>]` when
resident nodes in a stage take the place of a deferred archive. The
builder requires the overlay to replace every member of the named archive.

Use `--product-overlay` to assemble and validate a product over a base
disk while preserving the base's inode timestamps and any larger growth
ceiling. With `--eager-overlay`, lazy artifact declarations install
resident files, and lazy ZIP archives unpack into the disk. The eager
overlay requires a fully resident base and validates the resulting image.

With `--materialize-lazy <program-mirror>`, the builder first makes every
deferred file the base inherits resident, standalone files and archive
members alike, before inheritance rules and overlay checks see the base.
Each `kandelo-lazy:programs/<arch>/<path>` address is read from
`<program-mirror>/programs/<arch>/<path>`, as the hosts map those
addresses, and runtime-core checks the size and SHA-256 the image
declares before the bytes become the file's. A resource without a
declared SHA-256 is refused. Each file keeps its inode, owner, mode and
links. The output must defer nothing, so an overlay may not add lazy
entries. The CI base image builds its guest this way from a partial
shell and its program view (see [the CI base image](ci-base-image.md)).

With `materialize=in-place`, a file overlay makes an inherited standalone
lazy file resident. Its `src=` or `artifact=` supplies the bytes. The native
builder checks the inherited size, SHA-256, mode, and ownership. It writes
through a symlink at the declared path and preserves the inode and its aliases.

An overlay file with `archive_member=kandelo-lazy:...` sets the mode and
ownership of an existing regular member from the named verified lazy archive.
The bytes remain deferred. Declare the archive in an earlier stage or in the
base. For overlay files and directories, `group=games` resolves the GID from
the image's resident `/etc/group` in place of a numeric GID.

Use `inherit=required` to require a regular file from the base image.
`inherit=prefer` keeps a base file if present and installs the declared
eager source if absent. `inherit=set:<name>` applies that rule to related
files such as `dinit` and `dinitctl`. An incomplete set fails the build.
Inherited files must be resident and must be executable when the declared
mode has execute bits. `chmod=always` enforces a directory's declared mode
even when the base already provides it.

Each image groups its declarations in one manifest. Shared layers can have
their own manifests. A builder can select an install stage with a
`# @section name` heading. Entries in that section extend to the next
section heading, an include, or the end of the file.
Pass `path#*` with `--base` or `--standalone-product` to apply all stages
in file order. A standalone product starts from an empty filesystem, so
shared stages use their declared fallbacks. Between stages,
`# @include shared.kandelo-manifest#section` inserts a named stage from a
manifest in the same directory or below it. Included files and explicit stages
participate in the same overlay collision checks.
The native shell builder applies the shell's sections in file order. The
early eager archive section installs terminfo before the program overlays.
The later eager archive section installs desktop device data alongside the
data overlays.

The package-build image uses `images/vfs/manifests/build-image.kandelo-manifest`
for its resident SDK, interpreters, and unpacking tools. Its includes reuse
the shell's LLVM and developer-tool sections in order. The native builder
with `--eager-overlay` expands their archives and installs their program
files as resident entries so package builds can boot offline. This mode
requires a base without deferred entries and inherits its growth floor.
