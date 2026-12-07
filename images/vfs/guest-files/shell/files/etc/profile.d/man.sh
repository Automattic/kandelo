# mandoc: page formatted output through less (raw mode so mandoc's
# bold/overstrike and any SGR escape sequences render correctly
# instead of printing as literal escapes); less is a shell
# lazy-archive dependency and lazy-loads on first use, just like
# coreutils' cat. Search /usr/share/man for man pages.
export MANPAGER='less -R'
export MANPATH=/usr/share/man
