## Purpose

When Node.js runs Kandelo straight from the TypeScript sources (tests, `tsx` scripts, examples), every guest process Worker loads a process-worker bundle that the host builds with esbuild. That bundle carried its source map inline: about 3.5 MB of base64 text that each Worker keeps in its source string. A build or test that starts many processes paid for that text in every one of them. This PR stops each process Worker from holding its own copy of the map.

## Approach

`host/src/worker-adapter.ts` asks esbuild for a linked source map instead of an inline one. The bundle and its `worker-entry.mjs.map` are installed side by side in the same content-addressed directory, the map first so a Worker that starts from the bundle can always find it, and the directory name now covers both files. Stack traces still map to the TypeScript sources when Node's source-map support is enabled; the map is read only then. Installed packages use the prebuilt `host/dist` bundles and are not affected.

## Validation

Per-process memory on Node 24, macOS, `develop` at 793d24380e, with a local harness that starts 30 guest processes on one `NodeKernelHost`, waits until all are blocked and samples whole-process RSS, three alternating runs per side:

| | Run 1 | Run 2 | Run 3 |
|---|---:|---:|---:|
| `develop` | 36.4 MiB | 38.3 MiB | 36.7 MiB |
| This PR | 24.4 MiB | 24.1 MiB | 24.6 MiB |

That is about 12.7 MiB less per process, and about 390 MiB less RSS for the 30 processes. The benchmark suites were not run: the change is memory-only, and only the Node source-checkout path is affected.

`node-worker-adapter.test.ts` and the worker-adapter tests passed (23 tests), and the adapter test now checks that both files are installed and that the bundle references the map by file name rather than embedding it.
