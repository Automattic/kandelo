# raylib browser downloads

The shell fetches each executable as an individual Zstandard archive.
The resolver builds `raylib` first, including its normal ABI stamping and
fork instrumentation. The archive preserves those executable bytes and the
shell installs them at the same path with the same executable mode. The
original package still supplies direct users and prepared memory-group
variants.
