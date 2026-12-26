# Shared-library measurements

Compares a generated library linked shared and static on Node, Chromium,
Firefox and WebKit. Results and the design they support are in
[the design document](../../docs/plans/2026-12-24-linked-shared-libraries.md).

`build.sh OUT FUNCTIONS EXPORTED ADDRESSES DATA_BYTES` generates
and builds one size. Set `KANDELO_SHLIB_ONLY=1` to skip the static programs.

```sh
scripts/dev-shell.sh bash benchmarks/shared-libraries/build.sh \
  .scratch/scale/10k 10000 2000 10000 780000
scripts/dev-shell.sh bash -c '
  cd apps/browser-demos
  VITE_CONFIG_NATIVE_IGNORE_WARNING=true \
  KANDELO_BROWSER_DEMO_INPUTS=program-policy-test \
  KANDELO_SHLIB_BENCH_DIST=$PWD/../../.scratch/bench-dist \
  npx vite build --config ../../benchmarks/shared-libraries/browser/vite.config.ts'
scripts/dev-shell.sh bash -c '
  export KANDELO_SHLIB_BENCH_DIST=$PWD/.scratch/bench-dist
  cd host && npm run build
  npx tsx ../benchmarks/shared-libraries/measure.ts chromium \
    ../.scratch/scale ../.scratch/results/round1 10k'
node benchmarks/shared-libraries/summarize.mjs .scratch/results/round1
```

Memory is macOS `phys_footprint`, so that part runs only on macOS.

## The GL driver

`measure-gl.ts` compares the GL driver shared and static, with the program
and library of `host/test/fixtures/shared-gl`: start time, time to a first
frame, the cost of a GL call, and memory. It builds what it needs and uses the page
built above. Node has no WebGL 2, so its frame and draw times are those of the
tests' double.

```sh
scripts/dev-shell.sh bash -c '
  export KANDELO_SHLIB_BENCH_DIST=$PWD/.scratch/bench-dist
  cd host && npm run build
  npx tsx ../benchmarks/shared-libraries/measure-gl.ts chromium \
    ../.scratch/gl-bench 5
  npx tsx ../benchmarks/shared-libraries/measure-gl.ts chromium \
    ../.scratch/gl-bench 5 memory'
```

`memory` records the least and the most over 80 seconds with four programs
running. Compare the least: in WebKit the most is about 2 GB, with either
driver and already with one idle program, until the engine collects it.
