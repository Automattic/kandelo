set -eu

fail() { printf '%s\n' "$*" >&2; exit 1; }

# Compare coreutils' enumeration and explicit-path forms with statvfs. Reject
# header-only output and placeholder statistics, including after a reboot.
# File systems in memory share what is free, as ZFS data sets do. So the free
# part and the size change with every program, and only what is used must be the
# same in two looks.
check_row() {
    local filesystem total used available percent mount extra blocksize blocks free
    read -r filesystem total used available percent mount extra <<< "$1"
    test "$filesystem" = "$2"
    test "$mount" = "$3"
    test -z "$extra"
    test "$total" -gt 0
    test "$used" -ge 0
    test "$available" -ge 0
    test "$((used + available))" -eq "$total"
    read -r blocksize blocks free <<< "$(stat -f -c '%S %b %a' "$mount")"
    test "$free" -gt 0
    test "$used" -eq "$((blocksize * (blocks - free) / 1024))" ||
        fail "$mount: df says $used KiB are used, statvfs $((blocksize * (blocks - free) / 1024))"
}

# A file of 1 MiB in directory $1 counts as used, until it is removed.
check_written() {
    local before during after
    read -r _ _ before _ < <(df -P -k "$1" | tail -n 1)
    head -c 1048576 /dev/zero > "$1/df-probe"
    read -r _ _ during _ < <(df -P -k "$1" | tail -n 1)
    rm "$1/df-probe"
    read -r _ _ after _ < <(df -P -k "$1" | tail -n 1)
    test "$during" -ge "$((before + 1024))" || fail "$1: $before KiB were used, and $during with 1 MiB more"
    test "$after" -lt "$during" || fail "$1: $after KiB are used after the file is gone, $during before"
}

check_df() {
    local output
    output=$(df -P -k "$1")
    printf '%s\n' "$output"
    mapfile -t rows <<< "$output"
    test "${#rows[@]}" -eq 2 || fail "df $1 did not report exactly one filesystem row"
    check_row "${rows[1]}" "$2" "$3"
}

df
# Free are the files that still fit, used the inode numbers given out.
read -r filesystem files used free percent mount < <(df -P -i / | tail -n 1)
test "$used" -gt 0
test "$free" -gt 0
test "$files" -eq "$((used + free))"
all=$(df -P -k)
for mount in / /tmp /run /dev/shm /run/kandelo/exchange; do
    case "$mount" in
        /) source=kandelo-root ;;
        /run/kandelo/exchange) source=kandelo-exchange ;;
        *) source=tmpfs ;;
    esac
    found=0
    while IFS= read -r row; do
        if [[ "$row" = *" $mount" ]]; then
            check_row "$row" "$source" "$mount"
            found=$((found + 1))
        fi
    done <<< "$all"
    test "$found" -eq 1 || fail "df did not enumerate exactly one row for $mount"
    check_df "$mount" "$source" "$mount"
done
check_df /home/maker kandelo-root /
check_written /home/maker
check_written /tmp

# mtab and both proc mounts paths expose the same ordinary mount list.
test "$(cat /etc/mtab)" = "$(cat /proc/mounts)"
test "$(cat /proc/mounts)" = "$(cat /proc/self/mounts)"
entries=0
declare -A mount_ids parent_ids
while read -r id parent device root mount options rest; do
    actual=$(stat -c %d "$mount")
    major=$((((actual >> 32) & 0xfffff000) | ((actual >> 8) & 0xfff)))
    minor=$((((actual >> 12) & 0xffffff00) | (actual & 0xff)))
    test "$device" = "$major:$minor" || fail "mountinfo device $device disagrees with stat $major:$minor at $mount"
    test "$root" = /
    test -z "${mount_ids[$mount]:-}"
    mount_ids[$mount]=$id
    parent_ids[$mount]=$parent
    entries=$((entries + 1))
done < /proc/self/mountinfo
test "$entries" -eq 8
test "${parent_ids[/dev/shm]}" = "${mount_ids[/dev]}"
test "${parent_ids[/run/kandelo/exchange]}" = "${mount_ids[/run]}"
# Coreutils stat reads statx: a device node must retain both rdev components.
test "$(stat -c '%t:%T' /dev/input/event0)" = d:40
printf 'DF_FILESYSTEMS_OK\n'
