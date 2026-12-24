# Shared steps of the recipes that build an upstream Autotools or Meson
# release with the SDK: the X11 libraries and programs, and the LXDE desktop.
#
# WHY shell: package recipes are shell, and this is the part they repeat.
#
# A recipe sets SCRIPT_DIR and REPO_ROOT, sources this file, then calls
#
#   kandelo_upstream_begin                 source staged; sets the paths below
#   (patches, autoreconf)
#   kandelo_upstream_configure [args...]    configures for guest paths
#   kandelo_upstream_make [args...]
#   or kandelo_upstream_meson [args...] and kandelo_upstream_ninja [targets...]
#   kandelo_upstream_install_library       headers, archives, .pc files
#   or install_local_binary / install_local_runtime_file per output
#
# Paths: PKG_SRC, PKG_BUILD, PKG_STAGE (the DESTDIR of an install), PKG_OUT.
#
# Programs find their data at run time under the prefix they were configured
# with, so everything is configured for the guest's /usr, /etc and /var and
# installed through DESTDIR. A recipe must never configure with the build
# machine's output path.

source "$REPO_ROOT/scripts/package-build-roots.sh"

PKG_JOBS="${WASM_POSIX_BUILD_JOBS:-$(sysctl -n hw.ncpu 2>/dev/null || nproc)}"

kandelo_upstream_begin() {
    kandelo_package_load_source_metadata "$SCRIPT_DIR"
    kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
    source "$REPO_ROOT/sdk/activate.sh"
    PKG_NAME="$(basename "$SCRIPT_DIR")"
    PKG_SRC="$KANDELO_PACKAGE_WORK_DIR/src"
    PKG_BUILD="$KANDELO_PACKAGE_WORK_DIR/build"
    PKG_STAGE="$KANDELO_PACKAGE_WORK_DIR/stage"
    PKG_OUT="${WASM_POSIX_DEP_OUT_DIR:-$KANDELO_PACKAGE_WORK_DIR/out}"
    if [ -d "$PKG_OUT" ] && [ -n "$(find "$PKG_OUT" -mindepth 1 -print -quit)" ]; then
        echo "ERROR: $PKG_NAME output directory must start empty: $PKG_OUT" >&2
        return 1
    fi
    rm -rf "$PKG_BUILD" "$PKG_STAGE"
    mkdir -p "$PKG_BUILD" "$PKG_STAGE" "$PKG_OUT"
    kandelo_package_stage_primary_source "$PKG_NAME" "$PKG_SRC" "$KANDELO_PACKAGE_WORK_DIR"

    # Every library is static, so a link needs each package's private
    # requirements too: --static. The resolver composes the search path of
    # the whole dependency closure; a leaf package has none.
    export PKG_CONFIG="wasm32posix-pkg-config --static"
    export PKG_CONFIG_PATH="${WASM_POSIX_DEP_PKG_CONFIG_PATH:-}"
    # A distribution installs every header in one directory, and upstreams rely
    # on it: libXext includes X11/Xauth.h, whose package is only a private
    # requirement of a requirement, so its .pc files do not name it. The same
    # flags serve configure probes that do not use pkg-config.
    local pc_dir prefix
    PKG_DEP_CPPFLAGS=""
    PKG_DEP_LDFLAGS=""
    while IFS= read -r pc_dir; do
        prefix="${pc_dir%/*/pkgconfig}"
        [ -d "$prefix/include" ] && PKG_DEP_CPPFLAGS+=" -I$prefix/include"
        [ -d "$prefix/lib" ] && PKG_DEP_LDFLAGS+=" -L$prefix/lib"
    done < <(tr ':' '\n' <<<"$PKG_CONFIG_PATH")

    # The resolver publishes the output directory itself; a recipe run by hand
    # installs into the checkout's local-binaries/ instead.
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
        export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
        export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
    fi

    # Generators that run during the build are build-machine programs.
    # The dev shell's plain `cc` may be the SDK's own clang, which has no
    # build-machine headers.
    if [ -n "${NIX_CC_FOR_BUILD:-}" ]; then
        export CC_FOR_BUILD="$NIX_CC_FOR_BUILD/bin/cc"
    else
        export CC_FOR_BUILD=/usr/bin/cc
    fi
}

kandelo_upstream_configure() {
    # A recipe that ran autogen.sh or autoreconf has the build machine's copies
    # of config.sub and config.guess again. Scripts already done are left alone.
    kandelo_package_refresh_gnu_config "$PKG_SRC"
    (
        cd "$PKG_BUILD"
        # Upstream's configure is run through its path so that the build tree
        # stays separate from the source.
        "$PKG_SRC/configure" \
            --host="$(wasm32posix-configure --print-host)" \
            --prefix=/usr --sysconfdir=/etc --localstatedir=/var \
            --enable-static --disable-shared \
            --disable-dependency-tracking \
            CC=wasm32posix-cc CXX=wasm32posix-c++ \
            AR=wasm32posix-ar RANLIB=wasm32posix-ranlib \
            NM=wasm32posix-nm STRIP=wasm32posix-strip \
            CFLAGS="${PKG_CFLAGS:--O2}" CXXFLAGS="${PKG_CFLAGS:--O2}" \
            CPPFLAGS="$PKG_DEP_CPPFLAGS ${PKG_CPPFLAGS:-}" \
            LDFLAGS="$PKG_DEP_LDFLAGS ${PKG_LDFLAGS:-}" LIBS="${PKG_LIBS:-}" \
            "$@"
    )
}

kandelo_upstream_make() {
    make -C "$PKG_BUILD" -j"$PKG_JOBS" "$@"
}

kandelo_upstream_meson() {
    # The cross file sets the compiler and static linking; Meson reads a
    # cross build's flags from its options, not from the environment.
    meson setup "$PKG_BUILD" "$PKG_SRC" \
        --cross-file "$REPO_ROOT/sdk/meson/wasm32posix.ini" \
        --prefix=/usr --libdir=lib --sysconfdir=/etc --localstatedir=/var \
        -Dbuildtype=plain -Doptimization=2 \
        -Dc_args="$PKG_DEP_CPPFLAGS ${PKG_CPPFLAGS:-} ${PKG_CFLAGS:-}" \
        -Dcpp_args="$PKG_DEP_CPPFLAGS ${PKG_CPPFLAGS:-} ${PKG_CFLAGS:-}" \
        -Dc_link_args="$PKG_DEP_LDFLAGS ${PKG_LDFLAGS:-}" \
        -Dcpp_link_args="$PKG_DEP_LDFLAGS ${PKG_LDFLAGS:-}" \
        "$@"
}

kandelo_upstream_ninja() {
    ninja -C "$PKG_BUILD" -j"$PKG_JOBS" "$@"
}

kandelo_upstream_stage() {
    if [ -f "$PKG_BUILD/build.ninja" ]; then
        DESTDIR="$PKG_STAGE" meson install -C "$PKG_BUILD" --no-rebuild "$@"
        return
    fi
    make -C "$PKG_BUILD" install DESTDIR="$PKG_STAGE" "$@"
}

# Publishes a library's development files. Its .pc files name /usr, which is
# right in the guest and wrong on the build machine, so each finds its
# prefix from its own location instead.
kandelo_upstream_install_library() {
    local pc
    kandelo_upstream_stage "$@"
    # Libtool archives name absolute paths of the stage; pkg-config carries
    # the same facts.
    find "$PKG_STAGE" -name '*.la' -delete
    cp -R "$PKG_STAGE/usr/." "$PKG_OUT/"
    for pc in "$PKG_OUT"/lib/pkgconfig/*.pc "$PKG_OUT"/share/pkgconfig/*.pc; do
        [ -f "$pc" ] || continue
        sed -e 's|^prefix *=.*|prefix=${pcfiledir}/../..|' -e 's|=/usr/|=${prefix}/|' \
            "$pc" > "$pc.tmp"
        mv "$pc.tmp" "$pc"
        if grep -nE "=/usr|$KANDELO_PACKAGE_WORK_DIR" "$pc" >&2; then
            echo "ERROR: $pc names a path that is not relative to its prefix" >&2
            return 1
        fi
    done
}
