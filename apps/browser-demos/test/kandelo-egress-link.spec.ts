import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputer, waitForComputerBootInput } from "./support/kandelo-computer";
import { runTerminalCommand } from "./support/terminal-command";

// The browser's internet egress is a NAT link of its own
// (crates/runtime-core/src/netif.rs): the guest is 10.0.2.15, names
// resolve to made-up 198.18.0.0/15 addresses, and UDP beyond the computer
// fails with EHOSTUNREACH. Inside the guest 127.0.0.1 is the guest itself,
// so the dev server is reached by a name that resolves to it.

test.beforeEach(async ({ page }) => {
  test.setTimeout(240_000);
  await gotoComputer(page, "shell");
  await waitForComputerBootInput(page);
  await expect(page.locator(".kshell-host:visible .xterm-rows").first())
    .toContainText(/maker@[^:\s]+:[^\r\n]*\$\s*$/, { timeout: 120_000 });
});

test("internet streams leave from the guest's own NAT address", async ({ page, baseURL }) => {
  const port = new URL(baseURL!).port;
  const curl = await runTerminalCommand(page,
    `curl -s -o /dev/null -w 'egress %{remote_ip} %{local_ip}\\n' http://127.0.0.1.nip.io:${port}/`);
  // Any HTTP answer proves the stream; the dev server's status is not the point.
  expect(curl.output).toMatch(/egress 198\.1[89]\.\d+\.\d+ 10\.0\.2\.15\b/);
});

test("a UDP datagram for beyond the computer fails with EHOSTUNREACH", async ({ page }) => {
  // To one address outside: outside a session only the gateway is on the link,
  // and it cannot carry UDP. A broadcast is for the link itself and succeeds.
  // 192.0.2.0/24 is reserved for documentation (RFC 5737).
  // fbdoom waits after a fatal error, so the timeout also sends SIGKILL.
  const query = await runTerminalCommand(page, "timeout --kill-after=2s 20s fbdoom -query 192.0.2.1 2>&1; true");
  expect(query.output).toContain("UDP send failed: Host is unreachable");
});
