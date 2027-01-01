import { test } from "./support/persistent-page";
import { CageSession } from "./support/trusted-cage";
import { expect, type Page, type TestInfo } from "../playwright-test";
import { setInternalsOpen } from "./support/dock";

async function inspectGroup(page: Page) {
  await setInternalsOpen(page, true);
  await page.getByRole("tab", { name: "Config", exact: true }).click();
  const key = (name: string) => page.locator(".ktable tbody tr").filter({
    // Rows are `kandelo.memory_group.<id>.<section>.<counter>`, one block
    // per live group; the desktop's display group is the only one here.
    has: page.locator("td:first-child", { hasText: new RegExp("^kandelo\\.memory_group\\.\\d+\\." + name.replaceAll(".", "\\.") + "$") }),
  }).locator("td:last-child");
  await expect(key("backing.physicalExtentBytes")).toBeVisible({ timeout: 30_000 });
  const values = Object.fromEntries(await page.locator(".ktable tbody tr").evaluateAll(rows => rows.flatMap(row => {
    const cells = row.querySelectorAll("td");
    const name = cells[0]?.textContent ?? "";
    return name.startsWith("kandelo.memory_group.") && cells.length === 2
      ? [[name.slice("kandelo.memory_group.".length).replace(/^\d+\./, ""), cells[1].textContent ?? ""]] : [];
  })));
  const group = Number(values["admission.group"]);
  expect(group).toBeGreaterThan(0);
  expect(Number(values["backing.group"])).toBe(group);
  expect(Number(values["backing.sharedBytes"])).toBeLessThanOrEqual(Number(values["backing.allocatedBytes"]));
  expect(Number(values["backing.allocatedBytes"])).toBeLessThanOrEqual(Number(values["backing.physicalExtentBytes"]));
  expect(Number(values["backing.physicalExtentBytes"])).toBeLessThanOrEqual(Number(values["backing.maximumBytes"]));
  return values;
}

// Explicit opt-in config only; ordinary browser discovery excludes *.check.ts.
async function check(page: Page, info: TestInfo, run: (session: CageSession) => Promise<void>) {
  const session = new CageSession(page, info);
  try {
    await session.boot();
    await run(session);
    await session.assertQuiet();
    session.record({ passed: true, stage: "complete" });
  } catch (error) {
    session.record({ passed: false, error: String(error) });
    throw error;
  } finally {
    // Preserve the primary phase/error before asking a failed page for pixels.
    // A closed or unresponsive page must not erase the original evidence.
    session.record({ finishedAt: new Date().toISOString() });
    await page.screenshot({ path: info.outputPath("last.png"), timeout: 5000 })
      .catch(error => session.record({ screenshotError: String(error) }));
  }
}

test("trusted Cage accepts physical Foot input and retires its graphical processes", async ({ page }, info) => {
  await check(page, info, async session => {
    const before = await inspectGroup(page);
    session.record({ memoryGroupBefore: before });
    await session.graphics();
    await session.typeProofAndExitFoot();
    // The group ends with its last program. What init started at boot, such as
    // syslogd, is an ordinary program.
    await setInternalsOpen(page, true);
    await expect.poll(async () => {
      await page.getByRole("tab", { name: "Procs", exact: true }).click();
      await page.getByRole("tab", { name: "Config", exact: true }).click();
      await expect(page.locator(".ktable tbody tr").filter({ hasText: "kandelo.kernel" }).first()).toBeVisible();
      return page.locator(".ktable tbody tr").filter({ hasText: "kandelo.memory_group." }).count();
    }, { timeout: 60_000 }).toBe(0);
    const names = session.preparedProgramRequests.map(url => new URL(url).pathname.split("/").at(-1));
    expect(names).toContain("bash-shared.zip"); expect(names).toContain("cage-shared.zip"); expect(names).toContain("foot-shared.zip");
    expect(names).not.toContain("freeciv-client-shared.zip"); expect(names).not.toContain("freeciv-server-shared.zip");
    expect(names).not.toContain("scummvm-shared.zip");
  });
});

test("trusted Cage runs a packaged Freeciv local game after quit and relaunch", async ({ page }, info) => {
  await check(page, info, async session => {
    await session.playFreeciv();
    await session.quitGame();
    await session.typeProofAndExitFoot();
  });
});
