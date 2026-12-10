# linux-run

Run a Linux command from Kandelo's shell with `linux-run PROGRAM [ARG...]`.
The command participates in Kandelo pipelines and job control. For example,
`printf 'hello\n' | linux-run tr a-z A-Z` prints `HELLO`.

Use `linux-run --status` to see availability, your saved answer, and your
running instances. The first interactive invocation displays the selected
image size and memory allocation and asks whether to enable Linux. Use
`linux-run --enable` to save consent for scripts, or `linux-run --disable`
to revoke it. Use `linux-run --shutdown` to stop your Alpine instance.
Stopping the Kandelo machine stops all its Linux instances.

`linux-run` is a Kandelo package. It supplies the command and the agent used
to share files. The separate `linux-run-docs` package supplies its manual.
For a development image, select them with
`./run.sh partial shell linux-run linux-run-docs mandoc-browser-bundle`.
Previously saved images retain the packages they were built with. On Node,
`./run.sh run shell --partial -c 'linux-run --status'` runs the selected
partial image. A script can call `linux-run --enable` before its first Linux
command to record consent for that shell session.

Development hosts can opt in with the `linux` option on `NodeKernelHost`
or `BrowserKernel`. In the browser development app, add `linuxRun=1` to
the URL query. The Linux SDK and image load on first use. The base distro images
are read-only. Linux saves changes to its own filesystem in the Kandelo user's
home. A shell with an older `linux-run` package still uses temporary Linux
storage.
Linux programs use their own filesystem and home directory. They have
loopback access inside the instance. For external hostnames, the Kandelo
agent carries outgoing HTTP on port 80 and HTTPS on port 443. A browser
uses the machine’s configured fetch and CORS proxy settings. Node hosts with an offline network
link keep Linux offline. Raw TCP, external UDP, and inbound connections are
unavailable.

## Distros and commands

Alpine is the initial default. Use `linux-run --list-distros` to see the host's
catalog, `linux-run --distro debian PROGRAM` for one invocation, or
`linux-run --set-default debian` to save a different default.
`LINUX_RUN_DISTRO` also overrides the saved default for a command. Distros use
separate instances even for the same Kandelo user.

A login shell appends `${XDG_DATA_HOME:-$HOME/.local/share}/linux-run/current/bin`
to `PATH`. The first command in an instance populates that distro's program
wrappers. Kandelo programs come first, so use `linux-run PROGRAM` when a command
exists in both systems and you want the Linux one. Use `linux-run --sync-commands`
to refresh the wrappers after adding Linux programs. Config and regenerable
stamps follow `XDG_CONFIG_HOME` and `XDG_CACHE_HOME`.

## Installing programs in Linux

Use `linux-run sudo apk add jq` on Alpine. In Debian, run
`linux-run --distro debian sudo apt-get update --error-on=any` before installing
packages. If a Debian mirror returns a 404 for a package version, refresh the
package lists and retry the install.
Linux trusts a Kandelo session certificate for HTTPS. The browser still needs
access to the package mirror, either directly or through its configured
proxy. Installed packages remain available after restarting Linux.

## Where Linux changes are saved

Each Kandelo user and distro has its own disk image at
`~/.local/share/linux-run/<distro>/disk.img`. The image holds installed packages,
Linux system files, and the private Linux home. It stores allocated extents and
grows as Linux writes to them. The file stays with the user's home in a saved
Kandelo computer. Before exporting or copying the file, use
`linux-run --shutdown` to flush it. To restore the file separately, put it at
the same distro path with mode `0600`, owned by the destination Kandelo user.
A temporary Kandelo computer keeps the file for the lifetime of the computer.

The writable disk uses the Kandelo account's home even when the wrapper and
cache paths are configured through XDG variables. Linux mounts its own data at
`/data`, so that location is reserved while using the current package. Mounts such
as `/mnt/kandelo` continue to access Kandelo's filesystem as the Kandelo user.

## Working with Kandelo files

Linux sees your Kandelo home at the same absolute path. `linux-run vi ~/notes.txt`
can edit a Kandelo file, and `/mnt/kandelo` shows the machine's filesystem with
your permissions. The command maps its working directory to the same path for
a shared directory and otherwise to the corresponding path under `/mnt/kandelo`.
The `share=/absolute/path` entries in `~/.config/linux-run/config` add same-path
mounts. Changes to this list take effect after restarting the instance.

A background `linux-run --agent` handles those filesystem operations as the
Kandelo user. Linux root can act only through that agent's Kandelo permissions.
Shared directories use 9p. Locks are local to the kernel that acquired them,
and FIFO and socket files are unavailable through the mount. Absolute symlinks
resolve inside Linux. Linux uses its own private home for its own settings.

## Distributing optional Linux support

The package uses the pinned [Unkernel release] at `0.3.0-261130-3ef745b`.
That release contains a Linux 7.3.4 kernel and BusyBox in `unkernel.wasm` and supplies
Alpine Linux 3.24.4 and Debian 13.7 images. The browser credits list these
projects for computers that include `linux-run`. Keep the SDK and distro
images as separate downloads so they only load after first-use consent.

For a public Kandelo build that serves these binaries, provide the license
texts and notices and offer the complete corresponding source alongside the
exact binaries. [GPLv2 section 3] describes the equivalent-access option
for downloads. The source includes the release's build scripts, kernel
configuration and patches, and exact corresponding sources for the
redistributed packages that require them. The [Unkernel notices] and
[Debian redistribution guidance] are starting points for the inventory.
The Debian image also includes wland and Fedora's xwayland-satellite.
Use the [pinned kernel build and patches] and the distro images' installed
package databases to identify exact sources. Alpine's source recipes
identify the aports revision for each package. Debian's binary package
records identify the source names and versions, including rebuilds whose
binary version differs from the source version.

To build the app with optional Linux support, put the reviewed release
materials in `local-binaries/linux-run-source/v0.3.0-261130-3ef745b/` before
running `./run.sh build-browser`. Include `NOTICE.md`, the source archives
named in that notice, and a `SHA256SUMS` file with their hashes in the output
format of `shasum -a 256`. Use archive names beginning with `unkernel-`,
`linux-`, `alpine-`, and `debian-` for those components. Keep archive names
flat. Include separately built components as additional named archives.

The build verifies those files and the pinned kernel and distro digests.
It stages the binaries, license texts, and indexed source downloads together
under `__kandelo_linux_run/v0.3.0-261130-3ef745b/`. The credits link to the
source index. A build with the source directory absent omits the release
assets. A build with incomplete or mismatched inputs fails.

Serve that directory at the app's deployment path. HTTP Range support lets
the browser read just the parts of the EROFS image it needs. If the server
returns the whole image, Kandelo verifies its size and SHA-256 and reads
from a local browser URL. The full download starts only after Linux consent.
Serve EROFS images and source archives with identity encoding for range
requests. Their offsets and digests refer to the original bytes. Keep the
files at their versioned URLs for the lifetime of the release.

[Unkernel release]: https://github.com/pithings/unkernel/releases/tag/v0.3.0-261130-3ef745b
[pinned kernel build and patches]: https://github.com/pithings/unkernel/tree/v0.3.0-261130-3ef745b/kernel
[Unkernel notices]: https://github.com/pithings/unkernel/blob/v0.3.0-261130-3ef745b/THIRD-PARTY.md
[GPLv2 section 3]: https://www.debian.org/legal/licenses/gpl2
[Debian redistribution guidance]: https://www.debian.org/CD/vendors/legal

## Guest protocol

`linux-run` connects to a machine-local host service at `192.0.2.1:7022`.
The Kandelo kernel provides the process ID and effective user and group IDs
at connect time, outside the byte stream. Each machine keeps its own
instances, keyed by effective user ID and distro name. Linux commands run
as Linux UID 0 for Kandelo root and Linux UID 1000 for ordinary Kandelo
users.

The client sends `linux-run/<maximum-version>\n`. The server replies
`linux-run/<selected-version>\n`, or `error\n` followed by an ERROR
frame. After negotiation, each frame has a type byte, a flags byte
(currently zero), and a little-endian unsigned 32-bit payload length.
The numeric constants are in `packages/registry/linux-run/linux-run-protocol.h`
and `host/src/linux/protocol.ts`. Each protocol version allows an OPEN payload of
256 KiB and other frames of up to 16 KiB. Strings are UTF-8 without NULs.
The current Linux SDK places a further 65,535-byte bound on the arguments
and environment it passes to a single Linux command.

Each connection starts with one of these requests.

- OPEN starts with four unsigned little-endian 16-bit fields, in the
  order rows, columns, horizontal pixels, vertical pixels. Three bytes
  follow for the types of stdin, stdout, and stderr, in that order. Each
  file descriptor is closed (0), a pipe or file (1), or a terminal (2).
  The rest consists of up to 1,024 option fields. Each contains a tag,
  a little-endian unsigned 16-bit length, and a value. ARG repeats in
  argv order, starting with the program. ENV repeats with `NAME=value`
  entries. CWD is an absolute Linux path. DISTRO is a host-catalog name.
  TERM is a printable ASCII terminal name of at most 64 bytes. Version 3's
  KANDELO_CWD is an absolute path in the Kandelo filesystem.
- STATUS, LIST_DISTROS, and SHUTDOWN are control requests. STATUS and
  SHUTDOWN accept an optional distro name as text. LIST_DISTROS has an
  empty payload. Successful responses use the request type and return
  text. Each status response lists only this caller's instances.

On OPEN, the server can return PROGRESS text before OPENED. OPENED can carry the
distro hash and instance ID so the client can refresh its command cache.
After OPENED,
client DATA feeds stdin, EOF closes pipe stdin, SIGNAL carries a signal
name (such as `INT`), and RESIZE carries the same four fields as OPEN.
Server DATA carries stdout or terminal output, and STDERR carries pipe
stderr. An EXIT payload has a mode byte (0 for exit, 1 for signal), then
the exit code or Linux signal number. ERROR has a little-endian
unsigned 32-bit errno followed by message text.

Version 2 supports the case where stdout and stderr are a terminal and
stdin is a pipe or file, and the case where stdin and stderr are a terminal
and stdout is a pipe or file. TTY_DATA carries separate terminal keystrokes
when stdin is piped. QUIESCED acknowledges a stop after up to 300 ms of
waiting for Linux output to go quiet. This is a heuristic. Kandelo does
not see a Linux program stop itself.

Version 3 adds the file agent. AGENT_STATUS checks an authenticated user's
registration for a distro. AGENT_REGISTER sends the distro, caller's home,
and optional same-path mount roots as newline-separated text. A dedicated
agent connection answers one AGENT_REQUEST at a time with AGENT_REPLY.
Requests begin with an operation byte, followed by little-endian fields
and length-prefixed paths. Replies begin with a 32-bit errno, zero for
success. The broker takes the caller identity from the kernel and cancels
that user's instance if its registered agent disconnects.

Version 4 adds agent operations for opening, polling, reading, writing
and half-closing an HTTP(S) stream. The agent connects only to the private
service on `192.0.2.1:7023`. The service matches each connection to a
one-use grant and to the agent's kernel-reported identity before making
an HTTP request.

Version 5 adds DISK_OPEN and DISK_PUBLISH to the file agent. They accept no path
from the host. The agent opens its own Kandelo account's per-distro image and
returns a regular file handle with positioned I/O and fsync. The first boot
initializes and publishes a staging file. A version 4 client can still connect
to a version 5 host and runs with temporary Linux storage.
