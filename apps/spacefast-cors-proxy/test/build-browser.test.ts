import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { copyFile, mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { test } from "node:test";

const execute = promisify(execFile);
const repository = new URL("../../../", import.meta.url);
const piplet = await readFile(new URL("apps/signalling/piplet.php", repository));

async function build(t: { after: (fn: () => Promise<unknown>) => void },
  variables: Record<string, string> = {}, args: string[] = []) {
  const root = await mkdtemp(join(tmpdir(), "kandelo-browser-build-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  for (const directory of ["bin", "sdk", "scripts", "apps/signalling", "apps/browser-demos/node_modules"]) {
    await mkdir(join(root, directory), { recursive: true });
  }
  // Use the real CLI, including its shared flag parser and local-build result
  // handling. Substitute the expensive build steps at their process boundaries.
  for (const file of [
    "run.sh", "sdk/activate.sh", "scripts/browser-memory64-example-fixtures.sh",
    "scripts/wasm-artifact-guards.sh",
  ]) {
    await copyFile(new URL(file, repository), join(root, file));
  }
  await writeFile(join(root, "apps/signalling/piplet.php"), piplet);
  // Match the production shell boundary: deployment variables must be
  // explicitly forwarded as command arguments, not inherited accidentally.
  await writeFile(join(root, "scripts/dev-shell.sh"),
    'unset VITE_CORS_PROXY_URL VITE_KANDELO_SIGNALLING_URL VITE_KANDELO_USAGE_STATS_URL VITE_KANDELO_BUILD_ID\nexec "$@"\n');
  await writeFile(join(root, "scripts/setup.sh"), `printf '%s\\n' "$@" > setup-args.txt
printf '%s\\n' '{"schema":1,"policy":"source-only-v1","outcome":"succeeded","nodes":[]}'
`);
  // The collector builder is the only node script that writes output here.
  await writeFile(join(root, "bin/node"), `#!/bin/sh
if [ "$1" = apps/usage-stats/build.mjs ]; then mkdir -p "$(dirname "$2")" && echo built > "$2"; fi
exit 0
`, { mode: 0o755 });
  await writeFile(join(root, "bin/npm"), `#!${process.execPath}
const fs = require('node:fs');
const path = require('node:path');
const args = process.argv.slice(2);
const out = args[args.indexOf('--outDir') + 1];
const root = path.dirname(out);
fs.mkdirSync(path.join(out, 'vfs-groups'), { recursive: true });
for (const name of ['index.html', 'service-worker.js']) fs.writeFileSync(path.join(out, name), 'built');
fs.writeFileSync(path.join(root, 'usage.json'), JSON.stringify({
  url: process.env.VITE_KANDELO_USAGE_STATS_URL ?? null,
  build: process.env.VITE_KANDELO_BUILD_ID ?? null,
}));
fs.writeFileSync(path.join(out, 'deployment.json'), JSON.stringify({
  proxy: process.env.VITE_CORS_PROXY_URL ?? null,
  signalling: process.env.VITE_KANDELO_SIGNALLING_URL ?? null,
  base: process.env.VITE_BASE,
}));
`, { mode: 0o755 });
  const env = { ...process.env, ...variables, PATH: `${join(root, "bin")}:${process.env.PATH}` };
  for (const name of [
    "VITE_CORS_PROXY_URL", "VITE_KANDELO_SIGNALLING_URL", "WASM_POSIX_ALREADY_MATERIALIZED",
    "WASM_POSIX_USE_PR_STAGING", "WASM_POSIX_CI_BROWSER_SOURCE_AUTHORITY",
  ]) {
    if (!(name in variables)) delete env[name];
  }
  await execute("bash", ["run.sh", "build-browser", "--base", "/candidate/", "--out", "output", ...args],
    { cwd: root, env });
  assert.deepEqual(await readFile(join(root, "output/signalling/piplet.php")), piplet);
  const deployment = JSON.parse(await readFile(join(root, "output/deployment.json"), "utf8"));
  Object.defineProperties(deployment, {
    usage: {
      value: { ...JSON.parse(await readFile(join(root, "usage.json"), "utf8")), output: join(root, "output") },
    },
    setupArgs: {
      value: (await readFile(join(root, "setup-args.txt"), "utf8")).trimEnd().split("\n"),
    },
  });
  return deployment;
}

test("default static build ships PHP signalling and leaves Vite endpoint defaults unset", async t => {
  assert.deepEqual(await build(t), { proxy: null, signalling: null, base: "/candidate/" });
});

test("exported deployment endpoints cross the isolated build shell", async t => {
  const proxy = "https://proxy.example/?url=";
  assert.deepEqual(await build(t, {
    VITE_CORS_PROXY_URL: proxy, VITE_KANDELO_SIGNALLING_URL: "/custom/piplet.php",
  }), { proxy, signalling: "/custom/piplet.php", base: "/candidate/" });
});

test("Spacefast flags override exported endpoints without evaluating URL contents", async t => {
  const proxy = "https://proxy.example/?url=&literal=$(exit 97)`exit 98`";
  assert.deepEqual(await build(t, {
    VITE_CORS_PROXY_URL: "https://old.example/?", VITE_KANDELO_SIGNALLING_URL: "/old.php",
  }, ["--cors-proxy", proxy, "--signalling-url=/signalling"]),
  { proxy, signalling: "/signalling", base: "/candidate/" });
});

test("either deployment flag can be set independently", async t => {
  assert.deepEqual(await build(t, {}, ["--cors-proxy=/cors-proxy?url="]),
    { proxy: "/cors-proxy?url=", signalling: null, base: "/candidate/" });
  assert.deepEqual(await build(t, {}, ["--signalling-url", "/signalling"]),
    { proxy: null, signalling: "/signalling", base: "/candidate/" });
});

test("optional packages reach setup alongside deployment flags", async t => {
  const deployment = await build(t, {}, [
    "--with-package=flang-browser-bundle", "--cors-proxy=/cors-proxy?url=",
    "--with-package-group", "compilers-extra",
  ]);
  assert.equal(deployment.proxy, "/cors-proxy?url=");
  assert.deepEqual(deployment.setupArgs, [
    "packages", "--jobs", process.env.WASM_POSIX_LOCAL_BUILD_JOBS || "16",
    "--with-package", "flang-browser-bundle", "--with-package-group", "compilers-extra",
  ]);
});

test("explicitly empty exported endpoints retain their Vite override semantics", async t => {
  assert.deepEqual(await build(t, { VITE_CORS_PROXY_URL: "", VITE_KANDELO_SIGNALLING_URL: "" }),
    { proxy: "", signalling: "", base: "/candidate/" });
});

test("empty deployment flags fail instead of selecting a different service", async t => {
  for (const args of [["--cors-proxy="], ["--cors-proxy"], ["--signalling-url="], ["--signalling-url"]]) {
    await assert.rejects(build(t, {}, args), /requires a URL/);
  }
});

test("usage stats are off unless the flag names a same-origin collector", async t => {
  const off = await build(t, { VITE_KANDELO_USAGE_STATS_URL: "/from-environment" });
  assert.deepEqual(off.usage.url, "", "a caller's environment cannot enable counting");
  assert.equal(off.usage.build, "");
  await assert.rejects(readFile(join(off.usage.output, "usage-stats/collect.php")), { code: "ENOENT" });

  const on = await build(t, {}, ["--usage-stats-url", "usage-stats/collect.php"]);
  assert.equal(on.usage.url, "usage-stats/collect.php");
  assert.equal(await readFile(join(on.usage.output, "usage-stats/collect.php"), "utf8"), "built\n");

  for (const args of [["--usage-stats-url="], ["--usage-stats-url"], ["--usage-stats-url", "https://stats.example/collect"], ["--usage-stats-url=//stats.example/c"]]) {
    await assert.rejects(build(t, {}, args), /--usage-stats-url/);
  }
});
