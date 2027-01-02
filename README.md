# Kandelo

Kandelo is an operating system kernel for WebAssembly (Wasm). It runs Unix-style
software — shells, editors, web servers, databases, and games — in a browser
or Node.js. Programs use POSIX, the standard interfaces for files,
processes, pipes, signals, and sockets, to work together.

**[Try Kandelo in your browser](https://kandelo.dev/)** — open the Library
to create a computer. Nothing to install.

Kandelo is experimental. POSIX conformance is the goal; some interfaces are
incomplete or limited by WebAssembly and browser security rules.

See the [changelog](CHANGELOG.md) for dated progress updates and compatibility
notes.

## What runs on it

| Examples | What you can do |
|----------|-----------------|
| WordPress, nginx, PHP, MariaDB, SQLite | Run web apps and databases |
| Python, Ruby, Perl | Run scripts and language interpreters |
| SpiderMonkey-based Node.js runtime | Run JavaScript with a Node.js-compatible API |
| Clang/LLVM, C/C++ SDK | Compile and run C and C++ inside Kandelo |
| Git, Vim, nano | Work with source code in a terminal |
| bash, dash, GNU coreutils | Use shells, pipes, and familiar command-line tools |
| Freeciv | Play single-player or multiplayer strategy games |
| DOOM, Quake | Play single-player or multiplayer games with graphics and audio |
| LÖVE | Run Lua games |

See [software examples and versions](packages/README.md) for more. These are
upstream projects compiled through Kandelo's SDK; package recipes include
portability patches where needed.

## Quick start

To build locally, you need **macOS on Apple silicon or Linux (x86-64 or
ARM64)**, **Git**, and **[Nix](https://nixos.org/download/) with flakes
enabled**. Nix supplies the compilers, Node.js, and other build tools. On an
Intel Mac, run Linux natively or in a VM and use the `x86_64-linux` shell;
open the demo in a browser inside that Linux system, or forward port 5401 to
the Mac's localhost (for example `ssh -L 5401:127.0.0.1:5401 <vm>`).

```bash
git clone https://github.com/Automattic/kandelo.git
cd kandelo
git submodule update --init libc/musl sdk/rust/libc-upstream
./run.sh setup
./run.sh browser
```

Open the URL printed by the server, normally <http://127.0.0.1:5401>.
The first setup downloads tools and builds the software needed by the browser.
Later runs reuse cached builds. Run `./run.sh setup` again after pulling changes.
For full test preparation, use `./run.sh setup --all`; see [Contributing](CONTRIBUTING.md).

To try a package without building everything, compose a small shell that
carries only it: `./run.sh partial shell <package>`, then
`./run.sh browser --partial`. See
[Partial images](docs/package-management.md#partial-images).

The development server supplies the browser isolation settings Kandelo needs.
For custom hosting, see [Browser Support](docs/browser-support.md#directory-scoped-production-hosting).

To change Kandelo, run tests, or compile a C program, start with
[Contributing](CONTRIBUTING.md).

## Using the browser

The **Library** creates and reopens computers from Base Shell, Web Stack, or
WordPress images. **Activities** starts installed apps on the running computer
without rebooting it. Apps share that computer's files and processes.

DOOM, Quake, and Freeciv support multiplayer through browser network sessions.
Use the dock's network panel to invite friends; see
[multiplayer setup](docs-site/guide/current-ui.md#network-sessions).

Computers use browser disk storage by default. Temporary computers may be
cleaned up after 24 hours without opening them; keep one through Library to
retain it. Browser storage is not a backup.

**Persistence is experimental:** saved computers from this release will not
work in the next release. [Export important files](docs-site/guide/moving-files.md)
before updating Kandelo.
See [computer storage and retention](docs/browser-support.md#computer-library-and-retention).

### Move files into and out of Kandelo

Drop files onto the running computer or use **Send files**; the fallback
handler saves them inside Kandelo under `~/Downloads/`. To download a file
to your device, run this in the Kandelo terminal:

```sh
kandelo-publish ./report.pdf
```

Click **Save** on the output card. See the [file-transfer guide](docs-site/guide/moving-files.md)
for exporting directories, streaming command output, and agent instructions.

### Build C and C++ inside Kandelo

Create a **Base Shell** computer and open its terminal. The `cc` and `c++`
commands download the compiler tools on first use. Try this example:

```sh
cat > /tmp/hello.c <<'C'
#include <stdio.h>
int main(void) { puts("Hello, Kandelo!"); return 0; }
C
cc /tmp/hello.c -o /tmp/hello
/tmp/hello

# Build and run the same example as C++
cp /tmp/hello.c /tmp/hello.cpp
c++ /tmp/hello.cpp -o /tmp/hello-cpp
/tmp/hello-cpp
```

See the [in-Kandelo compiler guide](docs/sdk-guide.md#compile-inside-the-base-shell)
for details and current limits.

## How it works

```text
Programs (C, C++, Rust → Wasm)
    │ system calls through shared memory
    ▼
Kernel (Rust → Wasm, in a dedicated worker)
    │
    ▼
Host runtime (TypeScript → browser or Node.js APIs)
```

Each process runs in its own worker. One kernel manages the computer's
processes, files, and communication between programs. Programs link against
musl, a C library, and a small adapter that sends system calls to the kernel.
The host runtime starts workers and connects the kernel to network, display,
and other host APIs.

See the [architecture reference](docs/architecture.md) for the layers and
system-call flow, and [fork instrumentation](docs/fork-instrumentation.md)
for how Kandelo copies a running process.

## Capabilities and limits

Kandelo supports files and directories, processes and threads, pipes and
signals, sockets, terminals, and graphics/audio devices. Programs can share
one computer or communicate over virtual networks and browser WebRTC sessions.

Some system calls and flags are incomplete. WebAssembly also limits memory
protection, shared memory between processes, and asynchronous thread
cancellation. Browser internet traffic uses fetch/TLS bridges rather than
arbitrary raw TCP/UDP sockets.

See [POSIX status](docs/posix-status.md) for supported behavior and
[WebAssembly limitations](docs/wasm-limitations.md) for platform boundaries.
Browser APIs and file image formats can change: pin your Kandelo revision and
rebuild programs and images when their application binary interface (ABI)
changes. See [API stability](docs-site/reference/api-stability.md).

## Learn more

| I want to… | Start here |
|------------|------------|
| Use the browser app | [User guide](https://automattic.github.io/kandelo/guide/) |
| Build, change, or test Kandelo | [Contributing](CONTRIBUTING.md) |
| Integrate a reviewed patch | [Integration CLI](docs/agent-integration.md) |
| Compile a program | [C/C++ SDK](docs/sdk-guide.md) · [Rust SDK](sdk/rust/README.md) |
| Port software | [Porting Guide](docs/porting-guide.md) |
| Host Kandelo | [Static hosting](docs/browser-support.md#directory-scoped-production-hosting) · [Optional Spacefast hosting](apps/spacefast-cors-proxy/README.md#combined-kandelo-site) |
| Understand the internals | [Architecture](docs/architecture.md) · [Repository layout](docs/repository-organization.md) |
| See the projects that have helped Kandelo | [Credits](https://automattic.github.io/kandelo/guide/reference/credits) |

## License

- **GPL-2.0-or-later** for the platform: kernel, host runtime, SDK, build
  scripts, and examples.
- **MIT** for Kandelo code that becomes part of user programs, such as the C
  library's glue, the continuation library and the OpenGL ES driver. A few
  copied upstream headers keep their own permissive licenses.

Ported packages keep their upstream licenses. See [LICENSE](LICENSE) for the
full licensing model, including running your own proprietary programs, and
for every piece of third-party code kept in this repository.

## Credits

Kandelo is developed by [Automattic](https://automattic.com/), with help from
many open source projects, especially the os-test, libc-test, and Open POSIX
conformance suites and musl libc. See
[Credits](https://automattic.github.io/kandelo/guide/reference/credits) for
the full list.
