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
