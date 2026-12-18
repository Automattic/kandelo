/**
 * Write the image-family inputs that come from browser runtime contracts:
 * `packages/registry/<family>-vfs/services.json` as the browser's validator
 * normalizes it, as the `--activities` document `xtask image-family stage`
 * reads, and for `wordpress-family` the `wp-template` and `wp-config`
 * artifacts into the stage directory.
 *
 * WHY TypeScript: each input has one implementation that the browser runs
 * too. `parseComputerServices` is how the browser reads
 * `/etc/kandelo/services.json`, and the browser's image composer renders
 * WordPress configuration with `wordpressConfigTemplate` and
 * `renderWordPressConfig`. A Rust copy could drift from what the browser
 * accepts and writes. Removal condition: those browser contracts move to
 * Rust; then `xtask image-family stage` produces these itself.
 */
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";
import { renderWordPressConfig, wordpressConfigTemplate } from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";

const [family, activities, stage, ...extra] = process.argv.slice(2);
if (!["web-stack", "wordpress-family"].includes(family ?? "") || !activities || !stage || extra.length) {
  throw new Error("Usage: image-family-browser-inputs.ts web-stack|wordpress-family ACTIVITIES_JSON STAGE_DIR");
}
const services = parseComputerServices(readFileSync(`packages/registry/${family}-vfs/services.json`, "utf8"));
writeFileSync(activities, JSON.stringify({ version: 1, services }));
if (family === "wordpress-family") {
  writeFileSync(join(stage, "wp-template"), wordpressConfigTemplate("selectable"));
  writeFileSync(join(stage, "wp-config"), renderWordPressConfig("selectable", "/app", "http"));
}
