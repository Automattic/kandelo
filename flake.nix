{
  description = "kandelo dev environment";

  inputs = {
    # A locked nixpkgs-unstable revision. The clang, libcxx, qtbase,
    # qtdeclarative, qtshadertools and libwayland guest recipes must match
    # versions from it (binaryen matches kandeloBinaryen below), so move it (`nix flake update nixpkgs`) only
    # with them, after checking cache.nixos.org has the new revision for
    # every system below. Update other inputs by name (`nix flake update
    # rust-overlay`), never with a bare `nix flake update`.
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # Node only, on its own input so Node moves independently of the
    # toolchain pin above. Node before 24.19.0 aborts the process when a
    # Worker is terminated while it parses a CommonJS module (`FATAL ERROR:
    # v8::ToLocalChecked Empty MaybeLocal` in node::cjs_lexer::Parse;
    # nodejs/node#63323). Bump this input deliberately: flake.lock is a
    # package cache-key input, so every move rebuilds every package.
    nixpkgs-node.url = "github:NixOS/nixpkgs/nixos-26.05";
    # Swift 6.4.2, only for the optional swift-browser-bundle package
    # (packages.swift-bootstrap below). The toolchain pin above has Swift
    # 6.4.0, and nothing in the default shell uses Swift. Locked to a
    # revision whose Swift 6.4.2 is on cache.nixos.org for every system
    # below; move it only with the Swift version the Kandelo patches in
    # sdk/swift target.
    nixpkgs-swift.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, nixpkgs-node, nixpkgs-swift, rust-overlay, flake-utils }:
    flake-utils.lib.eachSystem [
      "aarch64-darwin"
      "x86_64-linux"
      "aarch64-linux"
    ] (system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };
        nodePkgs = import nixpkgs-node { inherit system; };
        swiftPkgs = import nixpkgs-swift { inherit system; };

        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

        changelogTools = with pkgs; [ bash gitMinimal python3 ];
        changelogRenderTools = changelogTools ++ (with pkgs; [
          openssl pkg-config
          # The changelog crates build native binaries. Only the workspace's
          # Rust channel applies here, without its Wasm targets or components.
          (rust-bin.fromRustupToolchain {
            inherit ((builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain) channel;
            profile = "minimal";
          })
        ]);
        mkChangelogShell = mkShell: packages: mkShell {
          inherit packages;
          shellHook = ''
            export KANDELO_DEV_SHELL_TOOL_PATH="${pkgs.lib.makeBinPath packages}"
            export PATH="$KANDELO_DEV_SHELL_TOOL_PATH:$PATH"
            export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
          '';
        };

        llvmPkg = pkgs.llvmPackages_23;
        llvmVersion = llvmPkg.llvm.version;
        # Binaryen 134 ahead of nixpkgs (which has 133): its wasm-opt carries
        # source-map call stacks (the scopes proposal) through every pass,
        # and fixes 133's constraint-analysis abort
        # (tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS). The
        # guest recipe packages/registry/binaryen must build the same tag.
        # Return to pkgs.binaryen once nixpkgs ships 134 or later. Checks
        # stay off: nixpkgs pins the spec testsuite to 133's submodule.
        kandeloBinaryen = pkgs.binaryen.overrideAttrs (old: {
          version = "134";
          src = pkgs.fetchFromGitHub {
            owner = "WebAssembly";
            repo = "binaryen";
            rev = "version_134.a";
            hash = "sha256-ilO9KIoYZH95rt6CZeh2CVG7MTcseTwb29MkeuHsaQs=";
          };
          doCheck = false;
        });

        kandeloLld = llvmPkg.lld.overrideAttrs (old: {
          # nixpkgs applies LLD's own patches from the lld/ subdirectory.
          postPatch = (old.postPatch or "") + ''
            patch -p2 < ${./sdk/lld/0001-kandelo-dynamic-symbol-index.patch}
          '';
        });

        # Combined tree so LLVM_PREFIX/bin contains clang + llvm-* + wasm-ld,
        # and LLVM_PREFIX/include/c++/v1 contains libc++ headers for generic
        # SDK consumers. The libcxx package itself builds from the exact
        # Nix-provided source paths exported below, not from these installed
        # headers.
        llvmTree = pkgs.symlinkJoin {
          name = "llvm-${llvmVersion}-tree";
          paths = [
            llvmPkg.clang-unwrapped
            llvmPkg.llvm
            kandeloLld
            llvmPkg.libcxx
            llvmPkg.libcxx.dev
          ];
        };
        qtHostVersion = pkgs.qt6.qtbase.version;

        # nixpkgs' qtbase takes wayland only where the platform has it
        # (modules/qtbase/default.nix:82), and that is what decides whether it
        # finds the Wayland::Scanner its own qtwaylandscanner is gated on
        # (qtbase src/tools/configure.cmake:5). Linux gets the generator and
        # its Qt6WaylandScannerTools CMake package from qtbase itself; darwin
        # gets neither, and a Qt Wayland cross-build there stops at
        # `Failed to find the host tool "Qt6::qtwaylandscanner"`.
        qtHostHasWaylandScanner =
          pkgs.lib.meta.availableOn pkgs.stdenv.hostPlatform pkgs.wayland;

        # The generator qtbase declined to build, built from qtbase's own src
        # and version so it cannot drift from the moc/rcc/uic beside it in
        # qtHostTree. Reusing that source also means no second fetch. The tool
        # is 1332 lines over QtCore alone; nix/qtwaylandscanner/CMakeLists.txt
        # carries the details.
        qtWaylandScanner = pkgs.stdenv.mkDerivation {
          pname = "qtwaylandscanner";
          inherit (pkgs.qt6.qtbase) version src;
          nativeBuildInputs = [ pkgs.cmake pkgs.ninja ];
          buildInputs = [ pkgs.qt6.qtbase ];
          # nixpkgs' qtPreHook fails any qtbase consumer that states no
          # wrapping choice. The scanner reads XML and writes C++; it loads no
          # Qt plugin, so it wants the plain binary Qt itself installs.
          dontWrapQtApps = true;
          postPatch = ''
            mkdir host-qtwaylandscanner
            cp ${./nix/qtwaylandscanner/CMakeLists.txt} host-qtwaylandscanner/CMakeLists.txt
          '';
          # $PWD is the unpacked qtbase root: preConfigure runs before the
          # cmake hook descends into its build directory.
          preConfigure = ''
            cmakeFlagsArray+=( "-DQTBASE_SRC=$PWD" )
          '';
          cmakeDir = "../host-qtwaylandscanner";
        };

        # Combined tree so QT_HOST_PATH is one prefix, the shape Qt's
        # cross-build CMake requires: it reads moc/rcc/uic out of
        # <prefix>/libexec and the QML generators out of the same place,
        # then loads the Qt6*Tools CMake packages from <prefix>/lib/cmake.
        # nixpkgs splits those across four derivations, so a bare
        # qtbase prefix resolves moc but fails on qmltyperegistrar.
        qtHostTree = pkgs.symlinkJoin {
          name = "qt-${qtHostVersion}-host-tree";
          paths = [
            pkgs.qt6.qtbase
            pkgs.qt6.qtbase.dev
            pkgs.qt6.qtdeclarative
            pkgs.qt6.qtdeclarative.dev
            pkgs.qt6.qtshadertools
            pkgs.qt6.qtshadertools.dev
          ] ++ pkgs.lib.optional (!qtHostHasWaylandScanner) qtWaylandScanner;
        };
        # nixpkgs' zigVersions recipe builds Zig 0.17.1 with LLVM 22.
        # The SDK still uses LLVM 23 for the final Kandelo executable link.
        kandeloZig = assert pkgs.zig_0_17.version == "0.17.1";
          pkgs.zig_0_17.overrideAttrs (old: {
            patches = (old.patches or [ ]) ++ [
              ./sdk/zig/0001-kandelo-target.patch
              ./sdk/zig/0002-delegate-executable-link.patch
              ./sdk/zig/0003-stdlib-musl.patch
            ];
          });
        devShellPackages = [
            kandeloZig
            rustToolchain
            # The wrapper supplies host `cc`, `c++`, `ar`, and linker tools
            # with the pinned Darwin/Linux SDK flags. llvmTree below carries
            # the complete unwrapped LLVM layout used by the Kandelo SDK.
            llvmPkg.clang
            llvmTree
            # Node 24, not 22: the host code constructs
            # WebAssembly.Memory with address: "i64" + BigInt
            # initial/max (memory64), which V8 12.4 (Node 22) does
            # not enable by default. V8 12.9 (Node 24) ships with
            # memory64 on, matching the host Macs the team develops
            # on (system-installed Node 24/25).
            nodePkgs.nodejs_24
            # Native Go used to build the source-verified Kandelo toolchain.
            pkgs.go_1_26
            # Bun: a JavaScriptCore-based runtime. We ship it so the host's
            # teardown reclamation path can be exercised on JSC (the same engine
            # as Safari) in addition to V8 (Node): `npm run test:teardown:engines`
            # in host/ runs host/test/teardown-reclaim.test.ts under both. See
            # docs/jsc-terminate-atomics-wait-workaround.md.
            pkgs.bun
            # Host Erlang for the OTP cross-build bootstrap. Use the
            # minimal interpreter set so CI does not pull in wxWidgets,
            # WebKitGTK, and Xorg just to run `erl`/`erlc`.
            pkgs.beam_minimal.interpreters.erlang_28
            pkgs.cmake
            # ninja — Qt's own configure selects it as the generator
            # whenever it is on PATH (QtProcessConfigureArgs.cmake:1136),
            # so it is the generator Qt builds and tests against.
            pkgs.ninja
            # meson — the build system GNOME/freedesktop packages (glib,
            # pango >= 1.43, GTK, …) moved to from autotools. The SDK pairs
            # it with a Kandelo cross file (sdk/meson/) so meson cross-builds
            # for the wasm target instead of probing the host.
            pkgs.meson
            # cargo-c (`cargo cbuild`) builds Rust crates as C libraries with
            # headers and .pc files; librsvg's meson build drives it. Upstream
            # names output files per target OS, in both its build and install
            # steps, and rejects an OS it does not list, so the SDK carries a
            # patch adding `kandelo` to both tables (`lib<name>.a`/`.so`, like
            # the other ELF-style unix OSes).
            (pkgs.cargo-c.overrideAttrs (old: {
              patches = (old.patches or [ ]) ++ [ ./sdk/rust/cargo-c-kandelo.patch ];
            }))
            pkgs.autoconf
            pkgs.automake
            pkgs.libtool
            pkgs.pkg-config
            pkgs.gnumake
            pkgs.bash
            # Package recipes are executed with exactly this declared PATH.
            # Keep the ordinary build-script utilities explicit so Darwin's
            # /usr/bin and ambient host package managers cannot become
            # undeclared fallbacks.
            pkgs.coreutils
            pkgs.findutils
            pkgs.gnused
            pkgs.gnugrep
            pkgs.gawk
            pkgs.diffutils
            pkgs.gzip
            pkgs.file
            pkgs.m4
            # GNU tar is a declared publisher input used for reproducible
            # archive creation across package build and publish scripts.
            pkgs.gnutar
            pkgs.wget
            pkgs.zstd
            pkgs.git
            kandeloBinaryen
            pkgs.wabt
            # wayland-scanner — host code generator for the Wayland DRI
            # port (docs/plans/2026-07-08-dri-wayland-compositor-plan.md).
            # It turns protocol XML (packages/registry/wayland-protocols/)
            # into C marshalling glue that consumers compile to wasm32.
            # This is the split `-bin` derivation (just the generator, no
            # libwayland), so it is darwin+linux clean — unlike the full
            # `wayland` library, whose meta.badPlatforms includes darwin
            # and which we therefore do NOT add here (it is Linux-only and
            # would break `nix develop` on the team's Macs). Its version
            # comes from the locked nixpkgs; the libwayland recipe
            # (`packages/registry/libwayland`) must pin the same wayland
            # version so its runtime matches the generated glue.
            # Consumers declare it as a `[[host_tools]]` prerequisite.
            pkgs.wayland-scanner
            # hwdata — build-machine data (pnp.ids) that libdisplay-info
            # and wlroots read through a native meson dependency.
            pkgs.hwdata
            # spirv-opt — qsb shells out to it for every shader built with
            # qt_add_shaders(... OPTIMIZED), which Quickshell's widgets
            # module uses.
            pkgs.spirv-tools
            # glslangValidator — the differential oracle for kandelo-glsl's
            # GLSL ES 1.00 compile status (crates/kandelo-glsl/tests/
            # glslang_oracle.rs, slice 4a plan decision E4). A test tool
            # only; nothing links glslang.
            pkgs.glslang
            # Qt 6 host tools — the code generators a Qt cross-build runs on
            # the build machine: moc, rcc, uic, qmltyperegistrar and
            # qmlcachegen. They emit plain C++ that consumers compile to
            # wasm32, so their role is wayland-scanner's, one layer up.
            #
            # Qt cross-builds require a host Qt of the *same* version as the
            # target: CMake reads it through QT_HOST_PATH and refuses a
            # mismatch. So the locked nixpkgs' Qt fixes the version the
            # qtbase and qtdeclarative recipes pin. Bumping nixpkgs moves
            # both.
            #
            # Taken from nixpkgs rather than built from the qtbase recipe's
            # own source: a host build would compile Qt twice per cold cache,
            # once natively and once for wasm32, to obtain generators whose
            # output is platform-independent.
            #
            # Both are darwin+linux clean — they are the ordinary desktop
            # derivations, and only their generators are used, never their
            # libraries, which target the host and cannot link into a
            # wasm32 program.
            qtHostTree
            # cbindgen — required by Mozilla's JS/SpiderMonkey configure
            # path once Rust support is enabled.
            pkgs.rust-cbindgen
            # System tools that build scripts pull from /usr/bin or
            # other ambient host prefixes in non-pure shells. Pinning them via
            # the flake makes `nix develop --ignore-environment` work
            # (so `bash packages/registry/<pkg>/build-*.sh` reproduces CI
            # locally) and removes silent host-version drift between
            # darwin dev boxes and the Ubuntu CI runner. Each is
            # invoked by ≥1 build script:
            #   curl   — every download step (40+ scripts)
            #   perl   — openssl Configure, mariadb cmake codegen,
            #            wget configure, libxml2 (xmllint), etc.
            #   python3 — perl-cross checksize patch, ruby
            #            mkconfig, cpython itself, file's
            #            magic-build, etc.
            #   flex/bison — bash, m4, mariadb (yacc-style parsers)
            #   gperf  — fontconfig's fcobjshash.h (the release tarball
            #            ships only the .gperf input, not the output)
            #   xz/bzip2 — extracting .tar.xz/.tar.bz2 tarballs and linking
            #            xtask's source extraction helpers.
            #   patch  — applying *.patch files (mariadb, ruby)
            #   gh     — only used by stage-pr-staging release lookup
            pkgs.curl
            pkgs.perl
            pkgs.python3
            # Ruby's standard Psych parser is used by workflow trust tests
            # so workflow contracts are checked as YAML data.
            pkgs.ruby
            pkgs.flex
            pkgs.bison
            pkgs.gperf
            pkgs.xz
            pkgs.bzip2
            pkgs.gnupatch
            pkgs.gh
            # GitHub workflow syntax and expression validation. ABI staging
            # plans invoke actionlint through scripts/dev-shell.sh so the
            # validation tool must be part of the pinned repository shell.
            pkgs.actionlint
            # Plans and repository audits use ripgrep for exact bounded path
            # and placeholder checks; do not fall back to an ambient host rg.
            pkgs.ripgrep
            # oras - used by trusted OCI artifact publish workflows to push
            # bytes to GitHub Packages / GHCR.
            pkgs.oras
            # rsync — packages/registry/vim/bundle-runtime.sh copies vim's
            #   runtime tree; build-sqlite-test-vfs-image.sh copies the
            #   SQLite test sources.
            # jq    — fetch-binaries / verify-release / publish-release
            #   parse manifest.json against expected schema.
            # unzip — sqlite source tarball is a .zip; tcl + several
            #   other releases also ship .zip.
            pkgs.rsync
            pkgs.jq
            pkgs.unzip
            # `zip` for build-vim-zip.sh / build-nethack-zip.sh which
            # bundle the vim/nethack runtime trees into the .zip
            # lazy-archives mounted by the shell VFS image. Note: the
            # `packages/registry/zip/` registry entry builds a wasm32 zip
            # binary for user programs — different from the host
            # packager pkgs.zip.
            pkgs.zip
            # texinfo provides `makeinfo` — autotools projects (bc,
            # gawk, m4, …) call it to generate .info docs from .texi
            # sources. Without it, configure passes (it's only
            # WANT_-but-not-required at configure time) and the build
            # dies later with "makeinfo: command not found" on every
            # `*.info` rule.
            pkgs.texinfo
            # help2man generates man(1) pages from a program's --help/
            # --version output. coreutils-docs runs it against a host-side
            # replay wrapper that echoes text captured from the real
            # coreutils.wasm running inside Kandelo — help2man only
            # reformats already-faithful text into troff.
            pkgs.help2man
            # The documentation generators upstream projects build their
            # man pages with; the <pkg>-docs recipes run them on the pinned
            # source (docs/porting-guide.md "Shipping man pages"). scdoc:
            # sway, foot, swaybg, cage, labwc. asciidoc and xmlto, with
            # DocBook XSL and the DocBook DTDs (whose XML catalogs reach
            # xsltproc through XML_CATALOG_FILES): git, dbus. Sphinx: LLVM's
            # command guide (llvm-cov, llvm-profdata). ronn: espeak-ng.
            pkgs.scdoc
            pkgs.asciidoc
            pkgs.xmlto
            pkgs.libxslt
            pkgs.docbook_xsl
            pkgs.docbook_xml_dtd_44
            pkgs.docbook_xml_dtd_45
            pkgs.python3Packages.sphinx
            pkgs.ronn
            # libfaketime provides `faketime`, which the determinism check
            # (scripts/check-determinism.sh → xtask check-determinism) uses to
            # run its two builds under distinct wall clocks. Without it the two
            # builds still differ by a few real seconds, but that weaker clock
            # variation can miss timestamp-embedding non-determinism; faketime
            # forces a large, deterministic clock skew so those gaps surface.
            pkgs.libfaketime
            # Mozilla CA bundle — Nix's curl is built against
            # cacert and looks up its bundle via SSL_CERT_FILE /
            # NIX_SSL_CERT_FILE / GIT_SSL_CAINFO. Pure-shell
            # (`scripts/dev-shell.sh` uses --ignore-environment)
            # strips those env vars from the parent, so without
            # cacert in the flake + the shellHook export below,
            # every HTTPS download fails with curl exit 77 ("Problem
            # with the SSL CA cert"). All ~50 build scripts fetch
            # sources via curl over HTTPS, so this is load-bearing.
            pkgs.cacert
            # libcrypt.so.1 (legacy SONAME) for host miniperl. Ubuntu
            # 24.04 dropped libcrypt.so.1 from default install (libc
            # split crypt(3) out into libxcrypt, which carries
            # libcrypt.so.2 only). perl-cross's host-side Configure
            # link-tests `crypt(3)`, succeeds against the Nix stdlib's
            # libxcrypt-2 symbol-aliases, and bakes
            # `DT_NEEDED libcrypt.so.1` into the resulting miniperl
            # ELF. The dynamic loader can't resolve `.so.1` without
            # this package, so the next make step
            # (`./miniperl_top make_patchnum.pl`) dies with
            # "cannot open shared object file". libxcrypt-legacy
            # explicitly carries the .so.1 SONAME and rpath-binds via
            # the gcc-wrapper.
            pkgs.libxcrypt-legacy
            # Host-side ncurses for MariaDB's Step 1 host build. Its
            # CMake unconditionally calls MYSQL_CHECK_READLINE →
            # FIND_CURSES (CMakeLists.txt:416 → cmake/readline.cmake)
            # even when -DWITH_EDITLINE=bundled is passed; without
            # this, configure fails with "Could NOT find Curses
            # (missing: CURSES_LIBRARY CURSES_INCLUDE_PATH)" before
            # `import_executables.cmake` is generated, so the wasm32
            # cross-build can't proceed. Nix's CMake searches Nix-store
            # paths only, so installing libncurses-dev on the host
            # doesn't help — the lib has to come from nixpkgs.
            pkgs.ncurses
            # xorg util-macros — m4 macros (XORG_MACROS_VERSION) that
            # libepoxy's configure.ac pulls in; its GitHub release
            # tarball ships no pre-generated configure, so
            # build-libepoxy.sh runs autoreconf and aclocal needs the
            # macro definitions. Host-side m4 only, no X libraries.
            pkgs.util-macros
            # vala, intltool, gtk-doc — LXDE's releases are source archives
            # with neither a configure script nor generated code. lxsession
            # and libfm contain Vala, which valac turns into C on the build
            # machine; intltoolize and gtkdocize supply the m4 macros and
            # makefile fragments their autogen.sh asks for. gettext compiles
            # their translations, and their scripts call which(1).
            pkgs.vala
            pkgs.intltool
            pkgs.gtk-doc
            pkgs.gettext
            pkgs.which
            # shared-mime-info, desktop-file-utils, libxml2: the compiled
            # MIME database and the list of programs that open each type,
            # which distributions generate when a package is installed. An
            # image ships them ready made. xmllint checks shared-mime-info's
            # source.
            pkgs.shared-mime-info
            pkgs.desktop-file-utils
            pkgs.libxml2
            # Host glib dev tools — glib-compile-resources and
            # glib-compile-schemas are compiled C programs (not
            # scripts), so the wasm32 glib port cannot provide them.
            # gdk-pixbuf and GTK3 builds invoke them at build time to
            # bundle GResource data and compile GSettings schemas. The
            # python tools (glib-mkenums, glib-genmarshal) come from
            # the target glib install's bin/ via pkg-config variables,
            # not from here. The GVDB formats both tools emit are
            # stable across glib versions.
            pkgs.glib.dev
            # sqlite3 CLI — host-side test helper. The WordPress
            # site-editor test (`packages/registry/wordpress/test/wordpress-
            # site-editor.test.ts`) polls the WP install's SQLite DB
            # via `execSync("sqlite3 ...")` to detect when WP is
            # ready; without this every poll prints "/bin/sh: 1:
            # sqlite3: not found" and the test eventually times out
            # at 10 minutes. Different from the wasm32 sqlite we
            # cross-build under packages/registry/sqlite/ — that's the
            # target binary, this is the host CLI used by tests.
            pkgs.sqlite
        ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            # Mozilla's host configure invokes xcrun directly on Darwin to
            # discover the macOS SDK. Use nixpkgs' implementation so exact
            # package-build PATHs do not fall back to /usr/bin or ambient
            # host prefixes.
            pkgs.xcbuild
        ];

        # A macOS SDK for the ONE build that needs a newer one than the dev
        # shell's default. SpiderMonkey's configure refuses any macOS SDK
        # older than its `mac_sdk_min_version()` (26.5 for ESR 153, in
        # build/moz.configure/toolchain.configure), and this nixpkgs pins the
        # default Darwin SDK at 14.4 -- so before this existed, the recipe
        # reached outside Nix for /Applications/Xcode.app instead, which is
        # how it came to depend on whichever Xcode the machine happened to
        # have. Exposed as an environment variable rather than added to
        # devShellPackages on purpose: putting it in the package set would
        # move SDKROOT for every host-side compile in the shell (perl's
        # miniperl, MariaDB's host tools, every configure probe) from 14.4 to
        # 26.5, and nothing but SpiderMonkey needs that.
        #
        # 26.5 and not the newest available: the failure this replaced was a
        # too-NEW SDK (see packages/registry/spidermonkey/build-spidermonkey.sh),
        # so the oldest version Mozilla accepts is the safest point to sit.
        # Raise it only when a SpiderMonkey upgrade raises the minimum.
        macosSdk = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin
          "${pkgs.apple-sdk_26}";
      in {
        packages.zig = kandeloZig;
        # LDC links LLVM's C++ API, and LDC 1.43 supports LLVM 18 through 22,
        # not the SDK's LLVM 23. LLVM 22 is the version LDC's own release
        # packages use. Its libraries and TableGen are optional inputs to the
        # D compiler bootstrap, alongside the main SDK.
        packages.d-llvm = pkgs.symlinkJoin {
          name = "kandelo-d-llvm-${pkgs.llvmPackages_22.llvm.version}";
          paths = [ pkgs.llvmPackages_22.llvm pkgs.llvmPackages_22.llvm.dev ];
        };
        # The Swift compiler that bootstraps the Kandelo-patched host Swift
        # compiler in packages/registry/swift-browser-bundle. Swift's
        # compiler is partly written in Swift, so building it needs an
        # existing Swift compiler (Swift's HOSTTOOLS bootstrapping). It is a
        # separate output, not a dev-shell package: its closure is several
        # GiB and its bin/ carries its own clang. The recipe realizes it
        # through the dev shell's KANDELO_NIX_BIN.
        packages.swift-bootstrap = assert swiftPkgs.swift.version == "6.4.2";
          swiftPkgs.swift;
        # The native world of the Kandelo CI base image (images/ci-base/):
        # the Node that runs the guest daemon, and the native SDK that SDK
        # tool delegation runs, which must be the guest SDK's exact LLVM
        # (llvmTree, with Kandelo's lld) and Binaryen. The image keeps this
        # closure in /nix/store, outside every PATH directory. Linux only.
        packages.ci-base-native = pkgs.symlinkJoin {
          name = "kandelo-ci-base-native";
          paths = [ nodePkgs.nodejs_24 llvmTree pkgs.binaryen ];
        };
        # Builds the image's own native programs: kandelo-cc and its
        # compiler plugin against llvmTree, the guest shim as a static musl
        # executable, and the host bundle with the same Node.
        devShells.ci-base-build =
          let
            muslTarget = "${pkgs.stdenv.hostPlatform.parsed.cpu.name}-unknown-linux-musl";
            packages = [
              (rustToolchain.override { targets = [ muslTarget ]; })
              llvmPkg.clang
              nodePkgs.nodejs_24
            ];
          in
          pkgs.mkShell {
            inherit packages;
            shellHook = ''
              export KANDELO_DEV_SHELL_TOOL_PATH="${pkgs.lib.makeBinPath packages}"
              export PATH="$KANDELO_DEV_SHELL_TOOL_PATH:$PATH"
              export KANDELO_MUSL_TARGET=${muslTarget}
              export LLVM_BIN=${llvmTree}/bin
              # As in the default shell: the plugin is built against the
              # LLVM/Clang that loads it.
              export KANDELO_LLVM_DEV=${llvmPkg.llvm.dev}
              export KANDELO_LLVM_LIB=${llvmPkg.llvm.lib}
              export KANDELO_CLANG_DEV=${llvmPkg.clang-unwrapped.dev}
              export KANDELO_CLANG_LIB=${llvmPkg.clang-unwrapped.lib}
              export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
            '';
          };
        devShells.changelog = mkChangelogShell pkgs.mkShellNoCC changelogTools;
        devShells.changelog-render = mkChangelogShell pkgs.mkShell changelogRenderTools;
        devShells.changelog-github = mkChangelogShell pkgs.mkShellNoCC (changelogTools ++ [ pkgs.gh ]);

        # The targeted PR checks for SDK tool delegation's sandbox
        # (scripts/ci-pr-check.sh sdk-sandbox-linux|sdk-sandbox-macos). They
        # compile with the SDK driver and its KandeloCallTypes plugin under
        # Landlock or sandbox-exec, so they need the default shell's Rust,
        # host compiler and LLVM, and nothing else. The LLVM tree takes
        # nixpkgs' lld in place of kandeloLld, which has no binary cache and
        # would build from source on every run; these checks do not link.
        devShells.sdk-sandbox =
          let
            packages = [ rustToolchain llvmPkg.clang ];
            llvm = pkgs.symlinkJoin {
              name = "llvm-${llvmVersion}-sdk-sandbox";
              paths = [ llvmPkg.clang-unwrapped llvmPkg.llvm llvmPkg.lld ];
            };
          in
          pkgs.mkShell {
            inherit packages;
            shellHook = ''
              export KANDELO_DEV_SHELL_TOOL_PATH="${pkgs.lib.makeBinPath packages}"
              export PATH="$KANDELO_DEV_SHELL_TOOL_PATH:$PATH"
              export LLVM_BIN=${llvm}/bin
              # As in the default shell: the plugin is built against the
              # LLVM/Clang that loads it.
              export KANDELO_LLVM_DEV=${llvmPkg.llvm.dev}
              export KANDELO_LLVM_LIB=${llvmPkg.llvm.lib}
              export KANDELO_CLANG_DEV=${llvmPkg.clang-unwrapped.dev}
              export KANDELO_CLANG_LIB=${llvmPkg.clang-unwrapped.lib}
            '';
          };

        devShells.default = pkgs.mkShell {
          packages = devShellPackages;

          shellHook = ''
            # On Darwin, nix develop can leave user profile and ambient
            # host prefix entries ahead of mkShell package bins. Reassert
            # the complete declared tool set, not only Rust, so package builds
            # cannot silently select host CMake, make, or another ambient
            # binary ahead of the flake-pinned version.
            export KANDELO_DEV_SHELL_TOOL_PATH="${pkgs.lib.makeBinPath devShellPackages}"
            export PATH="$KANDELO_DEV_SHELL_TOOL_PATH:$PATH"
            ${pkgs.lib.optionalString (system == "aarch64-linux") ''
              # mkShell repeats store include and prefix-map flags across
              # dependency roles. The compiler wrapper combines those roles
              # into one environment value, which can exceed Linux's per-value
              # exec limit on 4 KiB page hosts. Keep the first occurrence of
              # each repeated Nix store flag without changing search order.
              compact_nix_compile_flags() {
                ${pkgs.gawk}/bin/awk '{
                  for (i = 1; i <= NF; i++) {
                    flag = $i
                    if (flag == "-isystem" && $(i + 1) ~ /^\/nix\/store\//) {
                      flag = flag " " $(++i)
                    } else if (flag !~ /^-fmacro-prefix-map=\/nix\/store\//) {
                      printf "%s ", flag
                      continue
                    }
                    if (!seen[flag]++) printf "%s ", flag
                  }
                }' <<< "$1"
              }
              export NIX_CFLAGS_COMPILE="$(compact_nix_compile_flags "$NIX_CFLAGS_COMPILE")"
              export NIX_CFLAGS_COMPILE_FOR_BUILD="$(compact_nix_compile_flags "$NIX_CFLAGS_COMPILE_FOR_BUILD")"
              unset -f compact_nix_compile_flags
            ''}
            export LLVM_BIN=${llvmTree}/bin
            export LLVM_PREFIX=${llvmTree}
            export LLVM_VERSION=${llvmVersion}
            # mkShell's generic AR=ar/RANLIB=ranlib names fall through to
            # /usr/bin on Darwin because LLVM exposes llvm-* names. Apple ar
            # exits 255 when cc-rs sets ZERO_AR_DATE=1 for reproducible native
            # Rust archives, so bind these variables to the declared LLVM
            # tools instead of ambient host binaries.
            export AR="$LLVM_BIN/llvm-ar"
            export RANLIB="$LLVM_BIN/llvm-ranlib"
            # Qt cross-builds resolve their host generators through this
            # prefix and refuse a host/target version mismatch, so it also
            # fixes the version a Qt recipe may declare.
            export QT_HOST_PATH=${qtHostTree}
            # The SDK builds its KandeloCallTypes compiler plugin
            # (sdk/src/plugin/build.sh) against the exact LLVM/Clang that
            # loads it. The headers are separate `dev` outputs that no tool
            # above references; naming them here makes `nix develop` realize
            # them, so the build never resolves them ad hoc.
            export KANDELO_LLVM_DEV=${llvmPkg.llvm.dev}
            export KANDELO_LLVM_LIB=${llvmPkg.llvm.lib}
            export KANDELO_CLANG_DEV=${llvmPkg.clang-unwrapped.dev}
            export KANDELO_CLANG_LIB=${llvmPkg.clang-unwrapped.lib}
            export WASM_POSIX_LLVM_LIBCXX_SOURCE=${llvmPkg.libcxx.src}
            export WASM_POSIX_LLVM_LIBUNWIND_SOURCE=${llvmPkg.libunwind.src}
            ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            # The newer-than-default macOS SDK described at `macosSdk` above.
            # Only the SpiderMonkey recipe reads these; the shell's own
            # SDKROOT/DEVELOPER_DIR stay on the nixpkgs default so no other
            # host-side build changes SDK underneath it.
            export KANDELO_MACOS_DEVELOPER_DIR="${macosSdk}"
            export KANDELO_MACOS_SDK_DIR="${macosSdk}/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
            ''}
            # CA bundle for HTTPS — pure-shell strips the user's
            # SSL_CERT_FILE; without an explicit re-export, every
            # `curl https://…` returns exit 77 ("Problem with the
            # SSL CA cert"). pkgs.cacert ships the Mozilla bundle.
            export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
            export NIX_SSL_CERT_FILE="$SSL_CERT_FILE"
            export GIT_SSL_CAINFO="$SSL_CERT_FILE"
            # Make libcrypt.so.1 findable at runtime for host miniperl
            # built by perl-cross. mkShell rpath-binds via gcc-wrapper
            # at link time, but if the perl-cross link line comes from
            # an unwrapped invocation (or the wrapper's rpath rules
            # don't fire for SONAME=.so.1), the dynamic loader falls
            # back to LD_LIBRARY_PATH. Belt-and-suspenders.
            export LD_LIBRARY_PATH="${pkgs.libxcrypt-legacy}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            # Put the worktree-local SDK shims on PATH so wasm32posix-cc
            # / wasm64posix-cc resolve without requiring contributors to
            # source sdk/activate.sh manually. Mirrors what activate.sh
            # does — kept idempotent + tolerant of being run from a
            # subdirectory by anchoring on the flake's repo root via
            # `git rev-parse`. Falls back to $PWD if git isn't usable
            # (shouldn't happen in this repo, but cheap to guard).
            __repo_root=$(git rev-parse --show-toplevel 2>/dev/null || echo "$PWD")
            if [ -d "$__repo_root/sdk/bin" ]; then
              export KANDELO_DEV_SHELL_TOOL_PATH="$__repo_root/sdk/bin:$KANDELO_DEV_SHELL_TOOL_PATH"
              export PATH="$__repo_root/sdk/bin:$PATH"
            fi
            # Same treatment for scripts/bin, which carries `cargo-xtask`.
            # `cargo xtask <verb>` is written throughout this tree (docs,
            # README, the porting skill, xtask's own messages) and resolves
            # nowhere without it: there is no cargo alias that can work,
            # because `[build] target` would build a host tool for wasm and
            # cargo cannot override that from inside an alias. See the
            # shim's own comment.
            if [ -d "$__repo_root/scripts/bin" ]; then
              export KANDELO_DEV_SHELL_TOOL_PATH="$__repo_root/scripts/bin:$KANDELO_DEV_SHELL_TOOL_PATH"
              export PATH="$__repo_root/scripts/bin:$PATH"
            fi
            if [ -f "$__repo_root/scripts/check-dev-shell-tools.sh" ]; then
              bash "$__repo_root/scripts/check-dev-shell-tools.sh"
            fi
            unset __repo_root
            echo "kandelo dev shell — LLVM ${llvmVersion}, Rust (pinned via rust-toolchain.toml), Node 24, Erlang 28 (minimal), SDK on PATH"
          '';
        };
      });
}
