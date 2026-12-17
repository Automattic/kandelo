# Tools

Repository-local tooling lives here.

- `xtask/` is the Rust automation CLI for package resolution, archive staging,
  index generation, ABI dumps, and related release tasks.
- `mkrootfs/` holds TypeScript composition helpers (declaration types,
  archive checks, lazy-file registration) that image scripts still import while
  they move to Rust. Images are built, and manifests read, with
  `cargo xtask vfs-image`.

General workflow entry points can remain under `scripts/`; reusable tools with
their own dependencies should live here.
