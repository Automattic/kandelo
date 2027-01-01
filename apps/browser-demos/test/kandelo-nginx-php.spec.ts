import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { readFileSync } from "node:fs";
import {
  gotoInPreview,
  gotoComputerOrSkip,
  computerAppPrefix,
  previewFrame,
} from "./support/kandelo-computer";

// The computer's own identity.title from its image's /etc/kandelo/demo.json.
const COMPUTER_TITLE = "nginx + PHP";
const declaredPhpVersion = readFileSync(
  new URL("../../../packages/registry/php/package.toml", import.meta.url), "utf8",
).match(/^version = "([^"]+)"/m)![1];

// The nginx + PHP-FPM demo serves Adminer as its landing page, auto-connected
// to a SQLite database that PHP-FPM seeds on the first request. A successful
// boot lands directly on the database schema (no login form) showing the
// seeded bookstore tables. A phpinfo-style status page lives at /info.php.
test("@slow Kandelo nginx+PHP demo auto-logs Adminer into the seeded SQLite database", async ({
  page,
}) => {
  test.setTimeout(300_000);

  await gotoComputerOrSkip(page, "nginx-php");
  // The preview is served under a prefix the service worker mints per computer,
  // so find the pane by the computer it shows and read the prefix from it.
  const appPrefix = await computerAppPrefix(page, COMPUTER_TITLE);

  const frame = previewFrame(page, COMPUTER_TITLE);

  // Auto-login drops us straight onto the schema page for the seeded database:
  // the two seeded tables must be visible, and no Adminer login form remains.
  await expect(frame.locator("body")).toContainText("authors", {
    timeout: 240_000,
  });
  await expect(frame.locator("body")).toContainText("books");
  await expect(frame.locator("body")).toContainText(/Kandelo SQLite demo/i);
  await expect(frame.locator('input[name="auth[db]"]')).toHaveCount(0);

  // The status page still renders through the same FastCGI stack.
  await gotoInPreview(frame, appPrefix, "info.php");
  await expect(frame.locator("body")).toContainText("PHP-FPM on WebAssembly", {
    timeout: 120_000,
  });
  await expect(frame.locator("body")).toContainText(declaredPhpVersion);
});
