import { test, type Page } from "../../playwright-test";

/**
 * Attach what Internals shows when a step that waits on a guest command's
 * output file gives up: the table on screen (the caller's VFS listing of
 * the file's directory), then the Procs table. A typed `swaymsg ... >
 * /tmp/file` line whose file never appears is then attributable: a file
 * of another name means the line arrived altered (keys lost or repeated),
 * a `swaymsg` still listed means it is blocked, and neither means the line
 * never ran (slice 7 Task 3c, the intermittent workspace-file defect). The
 * caller has opened Internals.
 */
export async function attachProcs(page: Page, name: string): Promise<void> {
  const table = () => page.locator(".ktable tbody tr").evaluateAll(elements =>
    elements.map(row => Array.from(row.querySelectorAll("td"), cell => (cell.textContent ?? "").trim()).join("\t")));
  let body = "";
  try {
    body += `listing:\n${(await table()).join("\n")}\n`;
    await page.getByRole("tab", { name: "Procs", exact: true }).click();
    body += `procs:\n${(await table()).join("\n")}\n`;
  } catch (error) {
    body += `unavailable: ${String(error)}\n`;
  }
  await test.info().attach(name, { body, contentType: "text/plain" });
}
