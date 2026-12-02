/** The catalog, its README table and the deployable collector agree. */
import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildCollector, catalogMarkdown, readCatalog, readmeCatalogSection, validateCatalog } from "../build.mjs";

test("the catalog is valid and every event is documented", async () => {
  const catalog = await readCatalog();
  const { readme, start, end } = await readmeCatalogSection();
  assert.equal(readme.slice(start, end), catalogMarkdown(catalog),
    "README.md is stale; run node apps/usage-stats/build.mjs --readme");
  assert.match(readme, /not a fixed or\s+complete set/, "the README says the catalog is a living list");
});

test("no catalog rule admits free text", async () => {
  const catalog = await readCatalog();
  for (const [name, pattern] of Object.entries(catalog.patterns as Record<string, string>)) {
    const regex = new RegExp(pattern);
    // Whitespace, slashes after a scheme, query strings and upper-case paths
    // are how URLs, commands and file names would look.
    for (const sample of ["rm -rf /", "https://example.com/a?b=c", "/home/user/notes.txt", "hello world", "a".repeat(200)]) {
      assert.equal(regex.test(sample), false, `pattern ${name} admits ${JSON.stringify(sample)}`);
    }
  }
});

test("invalid catalogs are rejected", async () => {
  const base = await readCatalog();
  const clone = () => structuredClone(base);
  const broken: [string, (catalog: ReturnType<typeof clone>) => void][] = [
    ["schema", c => { c.schema = "other/1"; }],
    ["delimiter", c => { c.patterns.id = "^a~b$"; }],
    ["anchor", c => { c.patterns.id = "a+"; }],
    ["bucket labels", c => { c.buckets.count.labels.pop(); }],
    ["bucket order", c => { c.buckets.count.bounds = [5, 2, 6, 21]; }],
    ["event name", c => { c.events["Bad Name"] = { description: "x" }; }],
    ["description", c => { c.events.visit.description = ""; }],
    ["unknown bucket", c => { c.events.visit.props.entry = "bucket:nope"; }],
    ["unknown pattern", c => { c.events.visit.props.entry = "pattern:nope"; }],
    ["unknown rule", c => { c.events.visit.props.entry = "anything"; }],
    ["empty enum", c => { c.events.visit.props.entry = []; }],
    ["pair", c => { c.events["boot.failed"].pairs = [["template", "missing"]]; }],
    ["name length", c => { c.events["a".repeat(97)] = { description: "x" }; }],
  ];
  for (const [label, mutate] of broken) {
    const catalog = clone();
    mutate(catalog);
    assert.throws(() => validateCatalog(catalog), /usage-stats catalog/, label);
  }
});

test("the built collector embeds this catalog once", async t => {
  const root = await mkdtemp(join(tmpdir(), "kusage-build-")); t.after(() => rm(root, { recursive: true, force: true }));
  const output = join(root, "nested", "collect.php");
  await buildCollector(output);
  const php = await readFile(output, "utf8");
  assert.equal(php.includes("__KANDELO_USAGE_CATALOG__"), false);
  const embedded = php.split("<<<'KANDELO_USAGE_CATALOG'\n")[1]!.split("\nKANDELO_USAGE_CATALOG,")[0]!;
  assert.deepEqual(JSON.parse(embedded), await readCatalog());
});
