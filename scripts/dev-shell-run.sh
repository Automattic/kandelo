#!/usr/bin/env bash
#
# scripts/dev-shell.sh runs its command through this, inside the dev shell.
#
# `nix develop` makes a folder for temporary files (/tmp/nix-shell.*) each
# time and never removes it. This removes it when the command has ended.
#
# The command replaces this process, so its process ID, exit status, signals
# and terminal are what they were without it. A process of its own waits for
# the end: the command and all it starts inherit the writing end of a pipe, so
# the pipe closes when the last of them has ended, however it ended.
#
# WHY shell: it runs in every dev shell, before anything is built.
set -u

# What the waiting process runs. Its environment is empty: it would find
# itself below otherwise.
if [ "${1:-}" = --remove-after ]; then
    folder="$2"
    trap '' HUP INT TERM
    # Hold on to nothing of the caller's, such as the lease of an agent job.
    for descriptor in /dev/fd/*; do
        descriptor="${descriptor##*/}"
        [ "$descriptor" -le 2 ] || eval "exec $descriptor>&-"
    done
    while read -r _; do :; done
    # Node.js and Python close the pipe in what they start. Leave the folder
    # to a server that still runs and was told to use it.
    processes="$(ps axeww -o command=)" || exit 0
    while IFS= read -r process; do
        case "$process" in
            *"--remove-after $folder"*) ;;
            *"$folder"*) exit 0 ;;
        esac
    done <<<"$processes"
    # A read-only folder, as some tests make, cannot be emptied.
    find "$folder" -type d ! -perm -u+rwx -exec chmod u+rwx {} \;
    rm -rf -- "$folder"
    exit 0
fi

folder="${NIX_BUILD_TOP:-}"
if [[ "$folder" == */nix-shell.* && -d "$folder" && ! -L "$folder" && -O "$folder" ]] &&
    mkfifo "$folder/ended"; then
    # Opened for both, a pipe waits for no other side. The two ends then open
    # at once, too.
    exec {both}<>"$folder/ended" {reading}<"$folder/ended" {running}>"$folder/ended" {both}>&-
    rm "$folder/ended"
    # A group of its own, which no signal to the command's group reaches. The
    # subshell ends at once, so the command gets no child it did not start.
    (
        set -m
        cd /
        env -i PATH="$PATH:/usr/bin:/bin" "$BASH" "$0" --remove-after "$folder" \
            <&"$reading" >/dev/null 2>&1 {running}>&- &
    )
    exec {reading}<&-
fi
# Nix also leaves the folder of the script that started this shell. It is empty
# by now, and named after this process: Nix became the shell, which became this.
[ -z "$folder" ] || rmdir -- "${folder%/*}/nix-develop-$$-"* 2>/dev/null
exec -- "$@"
