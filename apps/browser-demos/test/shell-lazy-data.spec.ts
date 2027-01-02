import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { runTerminalCommand } from "./support/terminal-command";

test("shell trust roots, speech, file-type and desktop data download only on first use", async ({ page }) => {
  test.setTimeout(240_000);
  const requests = new Map<string, string[]>();
  const assets = ["espeak-ng-data", "file-magic", "desktop-data", "ca-certificates"];
  page.on("request", request => {
    if (!["fetch", "xhr"].includes(request.resourceType())) return;
    const url = new URL(request.url());
    if (url.searchParams.has("import") || url.searchParams.has("url")) return;
    for (const asset of assets) {
      if (new RegExp(`/${asset}(?:-[^/]+)?\\.(?:zip|lite|pem)$`).test(url.pathname)) {
        const prior = requests.get(asset) ?? [];
        prior.push(request.url());
        requests.set(asset, prior);
      }
    }
  });
  await gotoComputerOrSkip(page, "shell");
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), {
    timeout: 120_000,
  }).toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
  expect([...requests.entries()]).toEqual([]);
  const command = [
    "set -eu",
    "espeak-ng --stdout hello > /tmp/lazy-speech.wav",
    'IFS= read -r -N 4 signature < /tmp/lazy-speech.wav',
    'test "$signature" = RIFF',
    "printf 'speech-data-ok\\n'",
    "file -b /etc/passwd",
    "sha256sum /etc/ssl/cert.pem",
    "test \"$(wc -c < /etc/ssl/certs/ca-certificates.crt)\" -lt 10000",
    "grep -Fx '    workspace_buttons yes' /usr/share/kandelo/sway/config",
  ].join("; ");
  for (let iteration = 0; iteration < 2; iteration++) {
    const result = await runTerminalCommand(page, command, "workspace_buttons yes", 120_000);
    expect(result.exitCode).toBe(0);
    expect(result.output).toContain("speech-data-ok");
    expect(result.output).toContain("ASCII text");
    expect(result.output).toContain(createHash("sha256").update(
      readFileSync(new URL("../../../images/rootfs/etc/ssl/cert.pem", import.meta.url)),
    ).digest("hex"));
    for (const asset of assets) expect(requests.get(asset), asset).toHaveLength(1);
  }
});
