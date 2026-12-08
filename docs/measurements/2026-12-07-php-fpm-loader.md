# PHP-FPM startup with eager and on-demand loader setup

**Keep on-demand setup for PHP-FPM.** With curl enabled at startup, the median within-pair change in time to first response was +3.4 ms in WebKit, +11.5 ms in Firefox and +1.0 ms in Chromium. Positive values mean preload was slower. In every browser the paired differences included both gains and losses. These data give no reason to add a PHP-FPM preload hint for the current bundled implementation. A separately fetched loader would introduce network and compilation costs and warrants its own cold-cache comparison.

## Results

All 72 launches produced a complete FastCGI success response from pool-worker PID 101 and confirmed the expected curl state. Browser versions were WebKit 27.2, Firefox 159.0 and Chromium 159.0.8154.6. Each slash separates the on-demand median from the preload median. The signed response change is calculated within each of six pairs before taking the median. Its range shows the smallest and largest individual pair differences. Whole-browser footprint varied across launches, with no consistent cross-engine memory advantage for preload. [All timings and footprint samples](2026-12-07-php-fpm-loader.csv)

| Browser | PHP configuration | Master ready (ms) | First response (ms) | Paired response change (ms, range) | Running browser (MiB) |
|---|---|---:|---:|---:|---:|
| WebKit | Built-ins | 335 / 343 | 340 / 350 | +8.2 (-3 to +31) | 897 / 893 |
| WebKit | curl | 720 / 719 | 725 / 724 | +3.4 (-90 to +110) | 1017 / 1039 |
| Firefox | Built-ins | 532 / 528 | 537 / 532 | +13.4 (-35 to +80) | 1247 / 1268 |
| Firefox | curl | 784 / 798 | 788 / 804 | +11.5 (-26 to +58) | 1338 / 1343 |
| Chromium | Built-ins | 326 / 321 | 345 / 340 | -3.7 (-19 to +28) | 814 / 814 |
| Chromium | curl | 537 / 534 | 555 / 552 | +1.0 (-5 to +16) | 872 / 871 |

## Experiment

PHP-FPM can load shared PHP extensions during startup. Does moving the host's loader setup ahead of guest startup improve time to a usable pool? The experiment compares the on-demand worker at `db1e0c13f` with the same worker calling `loader()` just before `buildDlopenImports` returns. The executable imports the modern `kandelo.loader.v1` mapping extension. This proactively constructs per-worker loader bookkeeping, codecs and import bindings. Both worker bundles contain the complete implementation. The actual DynamicLinker and mapping of the guest extension follow the same first-use path in both arms. The generated bundles differed by one twelve-byte line. Splitting or fetching a loader chunk introduces a different startup cost.

The target was PHP 8.5.13 FPM with one static pool child, running on the official partial Bash/coreutils shell image. Each fresh browser booted the kernel and staged the identical FPM executable, extension, config and PHP script before starting the clock. Both configurations ignored system PHP ini files. One ran with built-ins only. The other supplied `-d extension=/tmp/curl.so`. The script returned its worker PID and either the libcurl version (8.11.1) or an explicit disabled marker. The master ran in the foreground and the fixture allowed the pool worker to run as guest root.

Start time was immediately before the host called `spawn`. Master readiness was the first FPM “ready to handle connections” notice. A FastCGI client connected to the guest TCP listener as soon as it appeared, submitted one request, and timed through the complete successful response, including the protocol end record. Native memory is the median of three whole-browser physical footprint samples beginning two seconds after the response, with master and child still live. It includes browser and kernel overhead. Sampling took place on macOS arm64 while other builds were active.

Each pair used two fresh browser processes with the same FPM configuration. The test ran on a shared build machine, so use the paired spread when interpreting differences of a few milliseconds. Runs balanced which arm went first across the two sweeps, each run in WebKit, Firefox and Chromium order. Browser startup, the app's image boot, and host-side fixture staging were outside the timer. Guest compilation, process launch, startup extension loading, pool fork and request handling were inside it.

| Input | SHA-256 |
|---|---|
| Partial shell disk | `191361724b09963996b5bdd8c0f7f1ffc6c869d417d72c289c62de9e7b512a29` |
| php-fpm.wasm | `8aebfe160fca1d87b3596d969e42eb8b3a1461998ff30d6c8dbf4ca80b297ab5` |
| curl.so | `70293a5d1ef246b25e0839672b053809be3995f01a00425c4286d7abc3e3aaef` |
