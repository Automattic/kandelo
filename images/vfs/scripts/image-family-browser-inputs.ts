/**
 * Write the `--activities` document `xtask image-family stage` reads:
 * `packages/registry/<family>-vfs/services.json` as the browser's validator
 * normalizes it.
 *
 * WHY TypeScript: `parseComputerServices` is how the browser reads
 * `/etc/kandelo/services.json`, and a Rust copy could drift from it. Removal
 * condition: it moves to Rust; then `xtask image-family stage` reads
 * `services.json` itself.
 */
import { readFileSync, writeFileSync } from "node:fs";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";

const [family, activities, ...extra] = process.argv.slice(2);
if (!["web-stack", "wordpress-family"].includes(family ?? "") || !activities || extra.length) {
  throw new Error("Usage: image-family-browser-inputs.ts web-stack|wordpress-family ACTIVITIES_JSON");
}
const services = parseComputerServices(readFileSync(`packages/registry/${family}-vfs/services.json`, "utf8"));
writeFileSync(activities, JSON.stringify({ version: 1, services }));
