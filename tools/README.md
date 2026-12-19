# Tools

Repository-local tooling lives here.

- `xtask/` is the Rust automation CLI for package resolution, archive staging,
  index generation, ABI dumps, and related release tasks.
  Its `vfs-image` command builds every VFS image and reads manifests for
  TypeScript callers (`images/vfs/lib/manifest-entries.ts`).

General workflow entry points can remain under `scripts/`; reusable tools with
their own dependencies should live here.
