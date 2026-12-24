# Steps shared by recipes that publish the programs, loadable modules and data
# of an upstream release. Source it after upstream-package.sh.
#
# WHY shell: package recipes are shell, and this is the part they repeat.
#
#   kandelo_upstream_stage                      upstream's own install step
#   kandelo_upstream_programs lxpanel lxpanelctl   each becomes <name>.wasm
#   kandelo_upstream_libtool_module DIR NAME OUT   one Libtool plugin, ready
#                                                  for dlopen()
#   kandelo_upstream_module_exports FILE...     link flags that give a program
#                                               what its plugins need
#   kandelo_upstream_data lxpanel-data.zip      everything else, as one archive
#
# An image installs the archive at `/`, so its files are where upstream's
# install step put them.

source "$REPO_ROOT/scripts/install-local-binary.sh"

# The resolver names the xtask it runs as; a recipe run by hand builds one.
kandelo_upstream_xtask() {
    if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
        "$WASM_POSIX_XTASK_BIN" "$@"
    else
        (cd "$REPO_ROOT" && cargo xtask "$@")
    fi
}

# Moves programs out of the stage into declared outputs. The installer applies
# each output's fork policy, which takes minutes of one CPU for a GTK program,
# so programs are installed at the same time, up to the job limit.
kandelo_upstream_programs() {
    local name pid pids=() failed=0
    for name in "$@"; do
        if [ "${#pids[@]}" -ge "$PKG_JOBS" ]; then
            wait "${pids[0]}" || failed=1
            pids=("${pids[@]:1}")
        fi
        mv "$PKG_STAGE/usr/bin/$name" "$KANDELO_PACKAGE_WORK_DIR/$name.wasm" || return 1
        install_local_binary "$PKG_NAME" "$KANDELO_PACKAGE_WORK_DIR/$name.wasm" "$name.wasm" &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        wait "$pid" || failed=1
    done
    return "$failed"
}

# Builds the plugin that DIR/Makefile calls NAME.la as the side module OUT.
#
# Upstream's Makefile compiles it, position independent. The SDK links it,
# because Libtool cannot make a Wasm side module; a recipe keeps Libtool from
# trying with `kandelo_upstream_make pkglib_LTLIBRARIES=`. A module carries no
# libraries: dlopen() binds its imports to the program's.
kandelo_upstream_libtool_module() {
    local dir="$PKG_BUILD/$1" name="$2" out="$3" objects
    objects="$(make -s --no-print-directory -C "$dir" \
        --eval "kandelo-objects: ; @echo \$(${name}_la_OBJECTS)" kandelo-objects)"
    [ -n "$objects" ] || { echo "ERROR: $1 has no plugin $name" >&2; return 1; }
    # shellcheck disable=SC2086 # a list of object names
    make -C "$dir" -j"$PKG_JOBS" CC="wasm32posix-cc -fPIC" $objects
    mkdir -p "$(dirname "$out")"
    # shellcheck disable=SC2086
    (cd "$dir" && wasm32posix-cc -shared -fPIC ${objects//.lo/.o} -o "$out.raw")
    # Instrumented like an executable, because a process can fork while one
    # of the module's functions is on the stack.
    bash "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$out.raw" -o "$out"
    kandelo_upstream_xtask stamp-abi-contract "$out"
    rm "$out.raw"
}

# A static program holds only the library members it uses, so it must link and
# export what its plugins import. FILE is a plugin, or a list of names like
# $WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS. Pass the flags to make, not to
# configure, whose test programs do not have the symbols.
kandelo_upstream_module_exports() {
    local file lists=()
    for file in "$@"; do
        case "$file" in
            *.so)
                lists+=("$KANDELO_PACKAGE_WORK_DIR/$(basename "$file" .so)-imports.txt")
                kandelo_upstream_xtask side-module-imports "$file" \
                    -o "${lists[${#lists[@]}-1]}" >&2 || return 1
                ;;
            *) lists+=("$file") ;;
        esac
    done
    sort -u "${lists[@]}" | sed 's/.*/-Wl,-u,& -Wl,--export=&/' | paste -sd ' ' -
}

# Packs what is left in the stage. Development files are not part of a
# running system; a library recipe publishes those itself.
kandelo_upstream_data() {
    rm -rf "$PKG_STAGE/usr/include" "$PKG_STAGE/usr/share/gtk-doc" \
        "$PKG_STAGE/usr/share/vala"
    find "$PKG_STAGE" \( -name '*.la' -o -name '*.a' -o -name '*.pc' \) -delete
    kandelo_upstream_xtask pack-tree "$PKG_STAGE" "$KANDELO_PACKAGE_WORK_DIR/$1"
    WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
        install_local_binary "$PKG_NAME" "$KANDELO_PACKAGE_WORK_DIR/$1" "$1"
}
