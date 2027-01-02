# syntax=docker/dockerfile:1
#
# The Kandelo CI base image: a Linux container that GitHub's runner can use
# as a job container and that presents as a Kandelo computer. Every program
# in /bin, /sbin, /usr/bin and /usr/sbin is a shim that runs the guest
# program of the same path in one Kandelo computer, which a daemon started
# by the first shim holds. Homebrew is not here: kandelo-dev/brew's
# Dockerfile installs it FROM this image. See
# docs/plans/2026-12-10-kandelo-ci-container-design.md.
#
# Build it with images/ci-base/build-ci-base-image.sh, which composes the
# guest image (the `guest` build context) with the Rust image builder and
# runs `docker buildx build` from the repository root.

ARG NIX_IMAGE=nixos/nix:2.36.0@sha256:746280551ddc1c72177d1a597c05eacac86dfaa18d5d649bf86411278bcd5470
ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

# Native world: Node, the native SDK (kandelo-cc, its compiler plugin, LLVM
# 23.1.3 with Kandelo's lld, Binaryen) and the host bundle, all from
# flake.nix. Debian's or apt.llvm.org's LLVM 23 is a different point
# release, and delegation needs the guest SDK's exact clang.
FROM ${NIX_IMAGE} AS native
# Kandelo's lld builds from source. Two builds of six jobs each keep it
# within a Docker Desktop VM's 8 GiB; all cores at once hung it.
RUN printf '%s\n' 'experimental-features = nix-command flakes' 'max-jobs = 2' 'cores = 6' >> /etc/nix/nix.conf
# Only what flake.nix reads, so edits elsewhere keep these layers.
WORKDIR /flake
COPY flake.nix flake.lock rust-toolchain.toml ./
COPY nix nix
COPY sdk/lld sdk/lld
COPY sdk/zig sdk/zig
COPY sdk/rust/cargo-c-kandelo.patch sdk/rust/
RUN nix build path:/flake#ci-base-native --out-link /opt/native \
 && nix develop path:/flake#ci-base-build --command true

FROM native AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY crates crates
COPY tools/xtask tools/xtask
COPY sdk/kandelo/continuation sdk/kandelo/continuation
COPY sdk/src/plugin sdk/src/plugin
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/build/target \
    nix develop path:/flake#ci-base-build --command bash -euo pipefail -c '\
      host="$(rustc -vV | sed -n "s/^host: //p")"; \
      cargo build --locked --release -p kandelo-cc --target "$host"; \
      cargo build --locked --release -p kandelo-guest-shim --target "$KANDELO_MUSL_TARGET"; \
      install -D -m 0755 "target/$host/release/kandelo-cc" /opt/kandelo/bin/kandelo-cc; \
      install -D -m 0755 "target/$KANDELO_MUSL_TARGET/release/kandelo-guest-shim" /opt/kandelo/bin/kandelo-guest-shim; \
      mkdir -p /opt/kandelo/lib; \
      bash sdk/src/plugin/build.sh /opt/kandelo/lib/KandeloCallTypes.so'
COPY host/package.json host/package-lock.json host/
RUN --mount=type=cache,target=/root/.npm \
    cd host && nix develop path:/flake#ci-base-build --command npm ci --no-audit --no-fund
COPY host host
# build-ci-base-image.sh generated the host's constants. The bundle checks
# them together with the C headers generated beside them.
COPY libc/glue libc/glue
COPY libc/musl-overlay libc/musl-overlay
# The daemon runs from tsup's bundle (no TypeScript loader), with only the
# host package's runtime dependencies beside it.
RUN --mount=type=cache,target=/root/.npm \
    cd host && nix develop path:/flake#ci-base-build --command bash -euo pipefail -c '\
      npx tsup --no-dts; \
      mkdir -p /opt/kandelo/host; \
      cp -a dist package.json package-lock.json /opt/kandelo/host/; \
      cd /opt/kandelo/host && npm ci --omit=dev --ignore-scripts --no-audit --no-fund'
COPY images/ci-base/guest-daemon.json.in /build/guest-daemon.json.in
# The closure the image carries: the native tools and the loader and
# library paths of the built programs. Their other store paths (sources
# in panic messages, headers) are strings, not dependencies. The shim is
# static and needs none.
RUN nix develop path:/flake#ci-base-build --command bash -euo pipefail -c '\
      native="$(readlink -f /opt/native)"; \
      ln -s "$native/bin/node" /opt/kandelo/bin/node; \
      cp -L "$native/lib/libjemalloc.so.2" /opt/kandelo/lib/libjemalloc.so.2; \
      printf "%s\n" "#!/opt/kandelo/bin/node --experimental-wasm-exnref" "import(\"/opt/kandelo/host/dist/guest-exec-daemon-main.js\");" \
        > /opt/kandelo/bin/kandelo-guest-daemon; \
      chmod 0755 /opt/kandelo/bin/kandelo-guest-daemon; \
      mkdir -p /etc/opt/kandelo; \
      sed "s|@NATIVE@|$native|g" /build/guest-daemon.json.in > /etc/opt/kandelo/guest-daemon.json; \
      roots="$native"; \
      for program in /opt/kandelo/bin/kandelo-cc /opt/kandelo/lib/KandeloCallTypes.so; do \
        for path in $(patchelf --print-interpreter "$program" 2>/dev/null || true) \
                    $(patchelf --print-rpath "$program" | tr : " "); do \
          case "$path" in /nix/store/*) roots="$roots $(echo "$path" | cut -d/ -f1-4)" ;; esac; \
        done; \
      done; \
      mkdir -p /closure/nix/store; \
      nix-store -qR $roots | xargs cp -a -t /closure/nix/store; \
      if grep -aq "ld-linux" /opt/kandelo/bin/kandelo-guest-shim; then \
        echo "the guest shim names a dynamic loader; it must be static" >&2; exit 1; fi'

# The shims, one link per guest program, as files to copy over the base.
FROM ${DEBIAN_IMAGE} AS shims
COPY --from=guest guest-programs.txt /guest-programs.txt
RUN set -eu; \
    while read -r program; do \
      mkdir -p "/out${program%/*}"; \
      ln -s /opt/kandelo/bin/kandelo-guest-shim "/out$program"; \
    done < /guest-programs.txt; \
    # WHY a native tail: the runner keeps a job container alive with
    # `docker create --entrypoint tail <image> -f /dev/null`, and that
    # process must not depend on the guest daemon, whose failure would
    # otherwise end the container. It is the one native program on PATH;
    # tail run by a guest program is the guest's own.
    rm -f /out/usr/bin/tail; \
    cp /usr/bin/tail /out/usr/bin/tail

FROM ${DEBIAN_IMAGE}
COPY --from=build /closure/nix /nix
COPY --from=build /opt/kandelo /opt/kandelo
COPY --from=build /etc/opt/kandelo /etc/opt/kandelo
COPY --from=guest rootfs.kandelo-disk kernel.wasm /opt/kandelo/guest/
# Debian's programs give way to the shims. This is the last RUN with a
# native shell: after it, a shell-form RUN starts /bin/sh, a shim, and runs
# in the guest. /usr/local is removed so the daemon creates it from the
# guest image below.
RUN set -eu; \
    install -d -m 0700 /run/kandelo; \
    rm -rf /usr/local /bin /sbin /usr/sbin /usr/bin
COPY --from=shims /out/ /
# Create /usr/local from the guest image's (seedFromImage), so Homebrew's
# prefix is the container's own directory, in the image layer, where native
# tar and the guest both see it.
RUN ["/opt/kandelo/bin/kandelo-guest-daemon", "--seed"]
# The guest user's home: a native caller's environment is the guest
# program's, and Docker would otherwise give it root's.
ENV HOME=/home/maker
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
CMD ["/bin/bash"]
