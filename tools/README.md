# Tools

Repository-local tooling lives here.

- `xtask/` is the Rust automation CLI for package resolution, archive staging,
  index generation, ABI dumps, and related release tasks.
- `mkrootfs/` holds the TypeScript manifest library that image composition
  scripts still import while they move to `cargo xtask vfs-image`. Images are
  built with `cargo xtask vfs-image`.

General workflow entry points can remain under `scripts/`; reusable tools with
their own dependencies should live here.
