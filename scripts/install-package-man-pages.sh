#!/usr/bin/env bash
# Shared steps for `<pkg>-docs` packages that ship a program's upstream
# manual pages as a lazy `/usr/`-mounted ZIP.
#
# A docs package pins the same source URL, SHA-256 and version as the
# package that builds the program, so the pages come from the very source
# tree the binary was built from (tests/package-system/
# package-docs-source-parity.test.ts keeps the two in step). Nothing here
# authors, paraphrases or copies a page from the host.
#
#   kandelo_man_pages_stage_source <recipe-dir>
#       Prepare the resolver work/output roots and stage the pinned,
#       verified upstream source. Sets KANDELO_MAN_PAGES_SOURCE to the
#       staged tree.
#
#   kandelo_man_pages_substitute <in> <out> <token=value>...
#       Fill in the placeholders upstream's own build substitutes into a
#       page template (`grep.in.1`, `php.1.in`, ...). Each token is replaced
#       literally; a token missing from <in> is a hard failure, so an
#       upstream template change cannot silently ship a stale page.
#
#   kandelo_man_pages_release_date <version> <version=YYYY-MM-DD>...
#       Print the named release's date (its release tag's date). Page
#       generators that stamp a date (scdoc, DocBook XSL) otherwise read
#       the build clock, which the dev shell pins to 1980. A version with
#       no recorded date is a hard failure, so a version bump has to
#       record its release date too.
#
#   kandelo_man_pages_date_epoch <YYYY-MM-DD>
#       Print the date's Unix time (midnight UTC), the SOURCE_DATE_EPOCH a
#       generator reads to date a page (scdoc, help2man).
#
#   kandelo_man_pages_scdoc <release-date> <in.scd> <out>
#       Render one page with the dev shell's scdoc, dated <release-date>,
#       the way upstream meson builds do (`scdoc < in > out`). scdoc is the
#       page generator of the wlroots-family projects (sway, foot, labwc).
#
#   kandelo_man_pages_capture_help <spec.json> <capture-dir>
#       For programs with no upstream manual: boot the declared kernel
#       (WASM_POSIX_DEP_KERNEL_DIR) over the declared base rootfs
#       (WASM_POSIX_DEP_ROOTFS_DIR) plus the files the spec names, and
#       record what each command prints for --help and --version
#       (images/vfs/scripts/capture-help-output.ts documents the spec).
#
#   kandelo_man_pages_capture_native_program <package> <name> <wasm> <capture-dir> [stdout|stderr]
#       Capture a single Wasm program that exits successfully. Help defaults
#       to stdout, and version always uses stdout. Use the declared kernel
#       and rootfs and stage the program at /usr/bin/<name> before running it
#       with Wasmtime.
#
#   kandelo_man_pages_help2man <capture-dir> <name> <out> [help2man-arg]...
#       Format one captured command with help2man. help2man runs a replay
#       wrapper that prints the captured bytes, so it only lays out text
#       the program printed inside Kandelo.
#
#   kandelo_man_pages_own_commands [--native] <docs-pkg> <owner-pkg> <version>
#           <name.section>=<host-file>... [<alias.section>=><name.section>]...
#       Pages for Kandelo's own commands, which Kandelo writes --help for:
#       capture each command installed at /usr/bin/<name> (with bash as
#       /bin/sh, so scripts run), require its --version to read
#       "<name> (Kandelo <owner-pkg>) <version>", take the NAME line from
#       the summary line after its usage line, date the page with Kandelo's
#       reference time, and install the pages as <docs-pkg>.zip, with each
#       alias=>page as a link. The docs package depends on the owner, bash,
#       coreutils, kernel and rootfs.
#
#   install_package_man_pages <docs-pkg> <tree-dir> <spec>...
#       Stage the named pages and install them as the package's declared
#       `<docs-pkg>.zip` output. Each spec is one of:
#
#         relpath[:destname]  copy <tree-dir>/relpath as destname
#         destname=target     destname is a symlink to page `target` in the
#                             same section (an installed alias command)
#
#       The man section comes from the destination name's extension:
#
#         doc/bash.1          -> share/man/man1/bash.1
#         less.nro:less.1     -> share/man/man1/less.1  (less keeps troff in .nro)
#         unxz.1=xz.1         -> share/man/man1/unxz.1 -> xz.1
#         tic.1m              -> share/man/man1/tic.1m
#         +lib/npm/man  -> lib/npm/man/man<N>/<page> symlinks to
#                                every page staged earlier, for a program that
#                                looks pages up in its own directory (npm help)
#
#       A missing page is a hard failure: upstream moving or renaming a
#       page must surface as a build error, not as `man foo` finding
#       nothing once the archive has shipped.

kandelo_man_pages_stage_source() {
    local recipe_dir="${1:-}"
    if [ -z "$recipe_dir" ] || [ ! -d "$recipe_dir" ]; then
        echo "kandelo_man_pages_stage_source: usage:" \
            "kandelo_man_pages_stage_source <recipe-dir>" >&2
        return 2
    fi
    local repo_root
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    # shellcheck source=/dev/null
    source "$repo_root/scripts/package-build-roots.sh"
    kandelo_package_load_source_metadata "$recipe_dir" || return
    kandelo_package_prepare_build_roots "$recipe_dir" wasm32 || return

    local label src
    label="$(basename "$recipe_dir")"
    src="$KANDELO_PACKAGE_WORK_DIR/upstream-src"
    rm -rf "$src"
    kandelo_package_stage_verified_source "$label" "$src" \
        "${WASM_POSIX_DEP_SOURCE_DIR:-}" "$WASM_POSIX_DEP_SOURCE_URL" \
        "$WASM_POSIX_DEP_SOURCE_SHA256" "$KANDELO_PACKAGE_WORK_DIR" || return
    KANDELO_MAN_PAGES_SOURCE="$src"
}

kandelo_man_pages_substitute() {
    local in="${1:-}" out="${2:-}"
    if [ "$#" -lt 3 ] || [ -z "$in" ] || [ -z "$out" ]; then
        echo "kandelo_man_pages_substitute: usage:" \
            "kandelo_man_pages_substitute <in> <out> <token=value>..." >&2
        return 2
    fi
    shift 2
    if [ ! -f "$in" ] || [ -L "$in" ]; then
        echo "kandelo_man_pages_substitute: template missing: $in" >&2
        return 1
    fi
    local content pair token value
    content="$(cat "$in"; printf x)"
    content="${content%x}"
    for pair in "$@"; do
        token="${pair%%=*}"
        value="${pair#*=}"
        if [ -z "$token" ] || [ "$token" = "$pair" ]; then
            echo "kandelo_man_pages_substitute: expected token=value: '$pair'" >&2
            return 2
        fi
        case "$content" in
            *"$token"*) ;;
            *)
                echo "kandelo_man_pages_substitute: $in has no '$token'" >&2
                return 1
                ;;
        esac
        content="${content//"$token"/"$value"}"
    done
    printf '%s' "$content" > "$out"
}

kandelo_man_pages_release_date() {
    local version="${1:-}"
    if [ "$#" -lt 2 ] || [ -z "$version" ]; then
        echo "kandelo_man_pages_release_date: usage:" \
            "kandelo_man_pages_release_date <version> <version=YYYY-MM-DD>..." >&2
        return 2
    fi
    shift
    local pair date=""
    for pair in "$@"; do
        if [ "${pair%%=*}" = "$version" ]; then
            date="${pair#*=}"
        fi
    done
    case "$date" in
        [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]) printf '%s\n' "$date" ;;
        "")
            echo "kandelo_man_pages_release_date: no release date recorded" \
                "for version $version" >&2
            return 1
            ;;
        *)
            echo "kandelo_man_pages_release_date: '$date' is not YYYY-MM-DD" >&2
            return 2
            ;;
    esac
}

kandelo_man_pages_date_epoch() {
    case "${1:-}" in
        [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]) ;;
        *)
            echo "kandelo_man_pages_date_epoch: '${1:-}' is not YYYY-MM-DD" >&2
            return 2
            ;;
    esac
    perl -MTime::Local=timegm -e '
        my ($y, $m, $d) = split /-/, $ARGV[0];
        print timegm(0, 0, 0, $d, $m - 1, $y), "\n";
    ' "$1"
}

kandelo_man_pages_scdoc() {
    local date="${1:-}" in="${2:-}" out="${3:-}" epoch
    if [ "$#" -ne 3 ] || [ -z "$date" ] || [ -z "$in" ] || [ -z "$out" ]; then
        echo "kandelo_man_pages_scdoc: usage:" \
            "kandelo_man_pages_scdoc <release-date> <in.scd> <out>" >&2
        return 2
    fi
    # scdoc prints SOURCE_DATE_EPOCH as a UTC date.
    epoch="$(kandelo_man_pages_date_epoch "$date")" || return
    mkdir -p "$(dirname "$out")"
    SOURCE_DATE_EPOCH="$epoch" scdoc < "$in" > "$out"
}

kandelo_man_pages_capture_help() {
    local spec="${1:-}" out="${2:-}"
    if [ "$#" -ne 2 ] || [ -z "$spec" ] || [ -z "$out" ]; then
        echo "kandelo_man_pages_capture_help: usage:" \
            "kandelo_man_pages_capture_help <spec.json> <capture-dir>" >&2
        return 2
    fi
    local repo_root kernel rootfs tsx_tmp status=0
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    kernel="${WASM_POSIX_DEP_KERNEL_DIR:?kernel dependency dir required}/kandelo-kernel.wasm"
    rootfs="${WASM_POSIX_DEP_ROOTFS_DIR:?rootfs dependency dir required}/rootfs.kandelo-disk"
    [ -f "$kernel" ] || { echo "kandelo_man_pages_capture_help: no $kernel" >&2; return 2; }
    [ -f "$rootfs" ] || { echo "kandelo_man_pages_capture_help: no $rootfs" >&2; return 2; }
    rm -rf "$out"
    # A short TMPDIR keeps tsx's IPC socket path under the macOS unix-socket
    # limit; the resolver's content-hashed work paths overflow it.
    tsx_tmp="$(mktemp -d /tmp/kandelo-help-capture.XXXXXX)"
    TMPDIR="$tsx_tmp" node "$repo_root/node_modules/tsx/dist/cli.mjs" \
        "$repo_root/images/vfs/scripts/capture-help-output.ts" \
        "$spec" "$out" "$kernel" "$rootfs" || status=$?
    rm -rf -- "$tsx_tmp"
    return "$status"
}

kandelo_man_pages_capture_native_program() {
    if [ "$#" -lt 4 ] || [ "$#" -gt 5 ]; then
        echo "Usage: kandelo_man_pages_capture_native_program <package> <name> <wasm> <capture-dir> [stdout|stderr]" >&2
        return 2
    fi
    local package="$1" name="$2" program="$3" out="$4" help_stream="${5:-stdout}"
    if ! [[ "$package" =~ ^[a-z0-9][a-z0-9._-]*$ && "$name" =~ ^[a-z0-9][a-z0-9._-]*$ ]]; then
        echo "Invalid package or command name for native help capture" >&2
        return 2
    fi
    if [ "$help_stream" != stdout ] && [ "$help_stream" != stderr ]; then
        echo "Invalid native help capture stream: $help_stream" >&2
        return 2
    fi
    local repo_root kernel rootfs work host_target runner action
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    kernel="${WASM_POSIX_DEP_KERNEL_DIR:?kernel dependency dir required}/kandelo-kernel.wasm"
    rootfs="${WASM_POSIX_DEP_ROOTFS_DIR:?rootfs dependency dir required}/rootfs.kandelo-disk"
    work="${KANDELO_PACKAGE_WORK_DIR:?package work dir required}/native-help-capture"
    mkdir -p "$work" "$out" || return
    runner="${WASM_POSIX_NATIVE_HELP_RUNNER:-}"
    if [ -z "$runner" ] || [ -z "${WASM_POSIX_XTASK_BIN:-}" ]; then
        host_target="$(rustc -vV | awk '/^host: / {print $2}')"
        [ -n "$host_target" ] || { echo "rustc did not report its host target" >&2; return 1; }
    fi
    if [ -z "$runner" ]; then
        (
            cd "$repo_root" || exit
            unset CC CXX AR RANLIB CFLAGS CXXFLAGS CPPFLAGS LDFLAGS RUSTFLAGS CARGO_ENCODED_RUSTFLAGS
            export CARGO_PROFILE_INSTRUMENTER_LTO=false
            cargo build --locked --profile instrumenter --target "$host_target" \
                --target-dir "$work/target" -p host-native
        ) || return
        runner="$work/target/$host_target/instrumenter/host-native"
    elif [ ! -x "$runner" ]; then
        echo "Native help runner is not executable: $runner" >&2
        return 1
    fi
    local xtask
    xtask=("${WASM_POSIX_XTASK_BIN:-}")
    if [ -z "${xtask[0]}" ]; then
        xtask=(cargo run --locked --quiet --manifest-path "$repo_root/Cargo.toml" -p xtask --target "$host_target" --)
    fi
    printf '%s\n' "/usr/bin/$name f 0755 artifact=command package=$package replaces=/usr/bin/$name" > "$work/capture.kandelo-manifest" || return
    "${xtask[@]}" vfs-image build "$work/capture.kandelo-manifest" "$repo_root/images/rootfs" \
        --repo-root "$repo_root" --base "$rootfs" --artifact "command=$program" \
        -o "$work/rootfs.kandelo-disk" || return
    local stream status
    for action in help version; do
        if "$runner" exec "$kernel" "$work/rootfs.kandelo-disk" "$program" \
            --env PATH=/usr/local/bin:/usr/bin:/bin -- "$name" "--$action" \
            > "$work/stdout" 2> "$work/stderr"; then
            stream=stdout
            if [ "$action" = help ]; then stream="$help_stream"; fi
        else
            status=$?
            cat "$work/stdout" "$work/stderr" >&2
            return "$status"
        fi
        cp "$work/$stream" "$out/$name.$action" || return
        [ -s "$out/$name.$action" ] || { echo "$name --$action produced no output" >&2; return 1; }
    done
}

kandelo_man_pages_help2man() {
    local capture="${1:-}" name="${2:-}" out="${3:-}"
    if [ "$#" -lt 3 ] || [ -z "$capture" ] || [ -z "$name" ] || [ -z "$out" ]; then
        echo "kandelo_man_pages_help2man: usage:" \
            "kandelo_man_pages_help2man <capture-dir> <name> <out> [help2man-arg]..." >&2
        return 2
    fi
    shift 3
    command -v help2man >/dev/null || {
        echo "kandelo_man_pages_help2man: help2man is not on PATH" >&2
        return 2
    }
    local help="$capture/$name.help" version="$capture/$name.version" wrap
    [ -f "$help" ] || { echo "kandelo_man_pages_help2man: no capture for $name" >&2; return 1; }
    # help2man runs "<wrapper> --help" and "<wrapper> --version" and names
    # the page after the wrapper, so the wrapper carries the command's name.
    wrap="$(mktemp -d "${TMPDIR:-/tmp}/kandelo-help2man.XXXXXX")"
    printf '#!/usr/bin/env bash\ncase "$1" in\n  --version) cat %q ;;\n  *) cat %q ;;\nesac\n' \
        "$version" "$help" > "$wrap/$name"
    chmod +x "$wrap/$name"
    mkdir -p "$(dirname "$out")"
    if ! help2man --no-info "$@" "$wrap/$name" > "$out"; then
        rm -rf -- "$out" "$wrap"
        return 1
    fi
    rm -rf -- "$wrap"
}

kandelo_man_pages_own_commands() {
    local native=0
    if [ "${1:-}" = --native ]; then
        native=1
        shift
    fi
    local pkg="${1:-}" owner="${2:-}" version="${3:-}"
    if [ "$#" -lt 4 ] || [ -z "$pkg" ] || [ -z "$owner" ] || [ -z "$version" ]; then
        echo "kandelo_man_pages_own_commands: usage:" \
            "kandelo_man_pages_own_commands [--native] <docs-pkg> <owner-pkg> <version>" \
            "<name.section>=<host-file>..." >&2
        return 2
    fi
    shift 3
    local work="${KANDELO_PACKAGE_WORK_DIR:-${WASM_POSIX_DEP_WORK_DIR:-}}"
    local repo_root epoch spec cap pages entry page name file files="" commands="" sep=""
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    # Kandelo's own tools have no release dates; Kandelo's one fixed
    # reference time dates their pages.
    epoch="$(sed -nE 's/^pub const KANDELO_REFERENCE_EPOCH_SECONDS: u64 = ([0-9_]+);$/\1/p' \
        "$repo_root/crates/shared/src/lib.rs" | tr -d _)"
    [ -n "$epoch" ] || { echo "kandelo_man_pages_own_commands: no reference epoch" >&2; return 1; }
    if [ "$native" = 0 ]; then
        # Script commands also need resident Bash and coreutils.
        files="{\"from\": \"${WASM_POSIX_DEP_BASH_DIR:?bash dependency dir required}/bash.wasm\", \"to\": \"/bin/bash\"}"
        files="$files, {\"from\": \"${WASM_POSIX_DEP_COREUTILS_DIR:?coreutils dependency dir required}/coreutils.wasm\", \"to\": \"/bin/coreutils\"}"
    fi
    cap="$work/help-capture"
    local aliases=()
    for entry in "$@"; do
        case "$entry" in
            *=\>*) aliases+=("${entry%%=>*}=${entry#*=>}"); continue ;;
        esac
        page="${entry%%=*}"
        file="${entry#*=}"
        name="${page%.*}"
        [ -f "$file" ] || { echo "kandelo_man_pages_own_commands: no $file" >&2; return 1; }
        if [ "$native" = 1 ]; then
            kandelo_man_pages_capture_native_program "$owner" "$name" "$file" "$cap" || return
            continue
        fi
        files="$files, {\"from\": \"$file\", \"to\": \"/usr/bin/$name\"}"
        commands="$commands$sep{\"name\": \"$name\", \"path\": \"/usr/bin/$name\"}"
        sep=", "
    done
    if [ "$native" = 0 ]; then
        spec="$work/help-capture.json"
        printf '{"files": [%s],\n "env": ["PATH=/usr/bin:/bin", "HOME=/tmp"],\n "commands": [%s]}\n' \
            "$files" "$commands" > "$spec"
        kandelo_man_pages_capture_help "$spec" "$cap" || return
    fi
    pages="$work/pages"
    rm -rf "$pages"
    local specs=() expected summary
    for entry in "$@"; do
        case "$entry" in *=\>*) continue ;; esac
        page="${entry%%=*}"
        name="${page%.*}"
        # Each tool's --version names its package and that package's version.
        expected="$name (Kandelo $owner) $version"
        if [ "$(head -n 1 "$cap/$name.version")" != "$expected" ]; then
            echo "kandelo_man_pages_own_commands: $name --version is not '$expected':" \
                "$(head -n 1 "$cap/$name.version")" >&2
            return 1
        fi
        # The summary is the one-line paragraph after the usage line's; the
        # NAME line takes it without its closing period.
        summary="$(awk 'seen == 1 && NF { line = $0; seen = 2; next }
            seen == 2 { if (NF) bad = 1; exit }
            !NF { seen = 1 }
            END { if (!bad) print line }' "$cap/$name.help")"
        summary="${summary%.}"
        [ -n "$summary" ] || {
            echo "kandelo_man_pages_own_commands: $name --help has no one-line summary" \
                "after its usage line" >&2
            return 1
        }
        SOURCE_DATE_EPOCH="$epoch" kandelo_man_pages_help2man "$cap" "$name" "$pages/$page" \
            --section="${page##*.}" --source=Kandelo --name="$summary" || return
        specs+=("$page")
    done
    install_package_man_pages "$pkg" "$pages" "${specs[@]}" ${aliases[@]+"${aliases[@]}"}
}

install_package_man_pages() {
    local pkg="${1:-}" tree="${2:-}"
    if [ "$#" -lt 3 ] || [ -z "$pkg" ] || [ -z "$tree" ]; then
        echo "install_package_man_pages: usage:" \
            "install_package_man_pages <docs-pkg> <tree-dir> <spec>..." >&2
        return 2
    fi
    shift 2

    # $pkg becomes a path component of $stage/$archive below (rm -rf/-f
    # targets). A bare package name is the only safe input there: a caller
    # typo that passes a path instead -- "../escape", "sub/pkg" -- must not
    # let those removals walk outside $work.
    case "$pkg" in
        ""|.|..|*/*)
            echo "install_package_man_pages: invalid package name: '$pkg'" >&2
            return 2
            ;;
    esac

    if [ ! -d "$tree" ] || [ -L "$tree" ]; then
        echo "install_package_man_pages: tree must be a real directory: $tree" >&2
        return 1
    fi

    local work="${KANDELO_PACKAGE_WORK_DIR:-${WASM_POSIX_DEP_WORK_DIR:-}}"
    if [ -z "$work" ]; then
        echo "install_package_man_pages: requires KANDELO_PACKAGE_WORK_DIR or" \
            "WASM_POSIX_DEP_WORK_DIR" >&2
        return 2
    fi

    local repo_root
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

    local stage="$work/$pkg-stage"
    rm -rf "$stage"

    local spec src dest target section dir
    for spec in "$@"; do
        target=""
        case "$spec" in
            +*)
                local mirror="${spec#+}" up page rel
                case "/$mirror/" in
                    //|*/../*|*/./*|*//*)
                        echo "install_package_man_pages: $pkg: invalid mirror '$spec'" >&2
                        return 2
                        ;;
                esac
                # From <mirror>/man<N>/ back up to the archive root.
                up="../$(printf '%s' "$mirror" | sed 's#[^/][^/]*#..#g')/"
                while IFS= read -r page; do
                    rel="${page#"$stage"/share/man/}"
                    mkdir -p "$stage/$mirror/$(dirname "$rel")"
                    ln -s "${up}share/man/$rel" "$stage/$mirror/$rel"
                done < <(find "$stage/share/man" \( -type f -o -type l \) | LC_ALL=C sort)
                continue
                ;;
            *=*)
                dest="${spec%%=*}"
                target="${spec#*=}"
                ;;
            *:*)
                src="${spec%%:*}"
                dest="${spec#*:}"
                ;;
            *)
                src="$spec"
                dest="$(basename "$src")"
                ;;
        esac
        case "$dest" in
            ""|*/*)
                echo "install_package_man_pages: $pkg: invalid page name '$dest'" >&2
                return 2
                ;;
        esac
        # A letter suffix names a subsection installed in the section's
        # directory, as upstream installs it (ncurses' man1/tic.1m).
        section="${dest##*.}"
        case "$section" in
            [1-9]|[1-9][a-z]|[1-9][a-z][a-z]) section="${section%"${section#?}"}" ;;
            *)
                echo "install_package_man_pages: $pkg: cannot infer a man section" \
                    "from '$dest'" >&2
                return 2
                ;;
        esac
        dir="$stage/share/man/man$section"
        mkdir -p "$dir"
        if [ -n "$target" ]; then
            case "$target" in
                ""|*/*)
                    echo "install_package_man_pages: $pkg: alias target must be a" \
                        "page in the same section: '$spec'" >&2
                    return 2
                    ;;
            esac
            if [ ! -f "$dir/$target" ] || [ -L "$dir/$target" ]; then
                echo "install_package_man_pages: $pkg: alias '$dest' names" \
                    "'$target', which is not a page staged earlier in man$section" >&2
                return 1
            fi
            ln -s "$target" "$dir/$dest"
            continue
        fi
        if [ ! -f "$tree/$src" ] || [ -L "$tree/$src" ]; then
            echo "install_package_man_pages: $pkg: expected man page missing:" \
                "$tree/$src" >&2
            return 1
        fi
        cp "$tree/$src" "$dir/$dest"
        chmod 644 "$dir/$dest"
    done

    local archive="$work/$pkg.zip"
    rm -f "$archive"
    bash "$repo_root/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$archive"

    # shellcheck source=/dev/null
    source "$repo_root/scripts/install-local-binary.sh"
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
        WASM_POSIX_INSTALL_LOCAL_MIRROR=0 \
        WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
            install_local_binary "$pkg" "$archive" "$pkg.zip"
    else
        WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
            install_local_binary "$pkg" "$archive" "$pkg.zip"
    fi
}
