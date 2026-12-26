set -eu
free_blocks() { /bin/df -Pk / | { read -r header; read -r filesystem total used free rest; echo "$free"; }; }

assert_hardlinks() {
    for name in hardlink-file hardlink-symbolic hardlink-fifo; do
        test "$(/bin/stat -c %i "/$name")" = "$(/bin/stat -c %i "/$name-alias")"
        test "$(/bin/stat -c %h "/$name")" -eq 2
    done
    IFS= read -r content < /hardlink-file
    test "$content" = 'hardlink state'
}

verified_byte() { /bin/dd if=/verified-reader bs=1 skip=5242880 count=1 status=none; }

case "$1" in
    create)
        # Downloaded contents take no room on the disk.
        before=$(free_blocks)
        /bin/dd if=/verified-reader of=/dev/null bs=65536 status=none
        test "$(free_blocks)" -eq "$before"
        test "$(verified_byte)" = V
        # A file that is still open keeps its space.
        /bin/dd if=/dev/zero of=/orphan bs=65536 count=64 status=none
        /bin/sync
        exec 4< /orphan
        held=$(free_blocks)
        /bin/rm /orphan
        /bin/sync
        test "$(free_blocks)" -le "$held"
        exec 4<&-
        /bin/sync
        test "$(free_blocks)" -gt "$held"
        printf 'hardlink state\n' > /hardlink-file
        /bin/ln /hardlink-file /hardlink-file-alias
        /bin/ln -s hardlink-file /hardlink-symbolic
        /bin/ln -P /hardlink-symbolic /hardlink-symbolic-alias
        /bin/mkfifo /hardlink-fifo
        /bin/ln /hardlink-fifo /hardlink-fifo-alias
        assert_hardlinks
        ;;
    recover)
        test "$(verified_byte)" = V
        assert_hardlinks
        : > /after-reboot
        ;;
    checkpoint)
        test "$(verified_byte)" = V
        assert_hardlinks
        test -e /after-reboot
        printf 'checkpoint data\n' > /hardlink-file-alias
        IFS= read -r content < /hardlink-file
        test "$content" = 'checkpoint data'
        ;;
    *) exit 93 ;;
esac
/bin/sync
printf 'SAVED_FILES_OK %s\n' "$1"
