# gzip

GNU gzip's manual pages ship in the `gzip-docs` lazy archive.

## `gunzip` and `zcat`

`gunzip` and `zcat` are the shell scripts upstream installs. They run `gzip
-d` and `gzip -cd`, so they need `/bin/sh` and a `gzip` on `PATH`. They cannot
be links to `gzip`: `gzip.c` sets `GNU_STANDARD` to 1 unless a build says
otherwise, and then gzip compresses whatever name it is started under.

Upstream's other scripts (`gzexe`, `uncompress`, `zcmp`, `zdiff`, `zegrep`,
`zfgrep`, `zforce`, `zgrep`, `zless`, `zmore`, `znew`) are not installed.
`/usr/bin/uncompress` comes from `posix-utils-lite`.
