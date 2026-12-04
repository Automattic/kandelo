import { build } from "esbuild";
import { cp, mkdir, mkdtemp, readdir, stat, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { join, resolve } from "node:path";
import { buildOptions, proxyEntry, sessionEntry } from "./build-options.mjs";

// Only consume the generated site. Never publish the repository or its tests.
const options = buildOptions(process.argv.slice(2), { site: true });
const source = options.source ? resolve(options.source)
  : fileURLToPath(new URL("../browser-demos/dist/", import.meta.url));
for (const name of ["index.html", "service-worker.js", "vfs-groups"]) await stat(join(source, name));
const isolationPaths = new Set(["/"]);
async function checkDirectory(directory, prefix = "") {
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    if (entry.isSymbolicLink() || entry.name.startsWith(".env") ||
        [".git", ".spacefast", "node_modules", "pages-vfs-products.private.json"].includes(entry.name) ||
        (prefix === "" && ["functions", "handler.ts", "handler.js", "handler.mjs", ".open-next"].includes(entry.name))) {
      throw new Error(`Not a publishable build: ${join(directory, entry.name)}`);
    }
    const path = `${prefix}/${entry.name}`;
    if (entry.isDirectory()) await checkDirectory(join(directory, entry.name), path);
    else if (/\.(?:html|m?js)$/.test(entry.name)) {
      isolationPaths.add(path);
      if (entry.name.endsWith(".html")) {
        // Header matching uses the requested URL, including clean URL aliases.
        const clean = path.replace(/\.html$/, "");
        isolationPaths.add(clean);
        if (entry.name === "index.html") {
          isolationPaths.add(`${prefix}/`);
          if (prefix) isolationPaths.add(prefix);
        }
      }
    }
  }
}
await checkDirectory(source);
const app = fileURLToPath(new URL("./", import.meta.url));
const scratch = fileURLToPath(new URL("../../.scratch/", import.meta.url));
await mkdir(scratch, { recursive: true });
const output = await mkdtemp(join(scratch, "spacefast-kandelo-build-"));
// A build made with --usage-stats-url carries the portable collector.
const usageStats = await stat(join(source, "usage-stats", "collect.php")).then(() => true, () => false);
await cp(source, output, {
  recursive: true,
  // The portable piplet mutates its PHP file on WP Cloud. Spacefast instead
  // owns signalling at /signalling through the database-backed Function below.
  // The portable collector likewise becomes the /usage-stats Function.
  filter: path => path !== join(source, "signalling", "piplet.php") && path !== join(source, "usage-stats"),
});
// Spacefast retired PHP Functions, so the collector there is the JavaScript
// port in apps/usage-stats/spacefast.ts, writing the same tables.
if (usageStats) {
  await build({
    entryPoints: [join(app, "../usage-stats/spacefast.ts")],
    outfile: join(output, "functions", "_usage-stats.mjs"),
    bundle: true, format: "esm", platform: "browser", target: "es2022",
  });
  await writeFile(join(output, "functions", "usage-stats.mjs"),
    'import handler from "./_usage-stats.mjs";\nexport default handler;\n');
}
if (!options.withoutProxy) {
  await mkdir(join(output, "functions", "cors-proxy"), { recursive: true });
  await build({
    stdin: { contents: sessionEntry(options.approved), resolveDir: app, sourcefile: "cors-proxy-session-entry.ts" },
    outfile: join(output, "functions", "_cors-proxy-session.mjs"),
    bundle: true, format: "esm", platform: "browser", target: "es2022",
  });
  await writeFile(join(output, "functions", "cors-proxy-session.mjs"),
    'import handler from "./_cors-proxy-session.mjs";\nexport default handler;\n');
  await build({
    stdin: { contents: proxyEntry(options.approved, { route: true }),
      resolveDir: app, sourcefile: "cors-proxy-entry.ts" },
    // A catch-all preserves Playground's /https://target path form as well as
    // the base route's encoded ?url= form, without claiming the static app.
    outfile: join(output, "functions", "cors-proxy", "_handler.mjs"),
    bundle: true, format: "esm", platform: "browser", target: "es2022",
    external: ["cloudflare:*"],
  });
  // CLI 0.5.0 detects `export default`, but not esbuild's equivalent
  // `export { binding as default }`. Keep a literal router entry and put
  // bundled code in an underscore-prefixed helper, which is never routed.
  await writeFile(join(output, "functions", "cors-proxy", "[...rest].mjs"),
    'import handler from "./_handler.mjs";\nexport default handler;\n');
}
await build({
  entryPoints: [join(app, "../signalling/spacefast/handler.ts")],
  outfile: join(output, "functions", "_signalling.mjs"),
  bundle: true, format: "esm", platform: "browser", target: "es2022",
});
await writeFile(join(output, "functions", "signalling.mjs"),
  'import handler from "./_signalling.mjs";\nexport default handler;\n');
await writeFile(join(output, "sf.jsonc"), JSON.stringify({
  $schema: "https://spacefast.com/schemas/sf.json",
  runtime: { kind: "functions", compatibilityDate: "2026-07-01" },
}, null, 2) + "\n");
// Pages and workers need isolation, but binary assets do not. A blanket rule
// forces assets above Spacefast's 100 MiB PHP-lane limit into an unservable path.
await writeFile(join(output, "_headers"), [...isolationPaths].sort().map(path => `${path}
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: require-corp
  Cross-Origin-Resource-Policy: same-origin
`).join("\n"));
console.log(output);
