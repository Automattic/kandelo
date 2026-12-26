/**
 * Write the image-family inputs that come from browser runtime contracts:
 * `packages/registry/<family>-vfs/services.json` as the browser's validator
 * normalizes it, as the `--activities` document `xtask image-family stage`
 * reads, and for `wordpress-family` the `wp-config` artifact into the stage
 * directory.
 *
 * WHY TypeScript: each input has one implementation that other TypeScript
 * uses too. `parseComputerServices` is how the browser reads
 * `/etc/kandelo/services.json`, and `wordpressConfig` writes the same
 * configuration for the single-site images. A Rust copy could drift from
 * them. Removal condition: those move to Rust; then
 * `xtask image-family stage` produces these itself.
 */
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";
import { wordpressConfig } from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";

const [family, activities, stage, ...extra] = process.argv.slice(2);
if (!["web-stack", "wordpress-family"].includes(family ?? "") || !activities || !stage || extra.length) {
  throw new Error("Usage: image-family-browser-inputs.ts web-stack|wordpress-family ACTIVITIES_JSON STAGE_DIR");
}
const services = parseComputerServices(readFileSync(`packages/registry/${family}-vfs/services.json`, "utf8"));
writeFileSync(activities, JSON.stringify({ version: 1, services }));
if (family === "wordpress-family") {
  writeFileSync(join(stage, "wp-config"), wordpressConfig("selectable"));
}
