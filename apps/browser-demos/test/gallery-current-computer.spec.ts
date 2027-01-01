import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoApp, waitForComputerBootInput } from "./support/kandelo-computer";
import { configureNewComputer, confirmKeepComputer } from "./support/computer-library";

test("exactly one saved computer is marked current, across computers sharing an image @slow", async ({ page }) => {
  test.setTimeout(400_000);
  await gotoApp(page, "/");
  await waitForComputerBootInput(page);
  const firstId = new URL(page.url()).searchParams.get("computer");
  expect(firstId).not.toBeNull();

  const libraryButton = page.getByRole("button", { name: "Library", exact: true });
  const library = page.getByRole("dialog", { name: "Computer Library", exact: true });
  const current = library.locator('[data-computer-id][aria-current="true"]');
  await libraryButton.click();
  await expect(current).toHaveCount(1);
  await expect(current).toHaveAttribute("data-computer-id", firstId!);
  await expect(current.getByText("Current computer", { exact: true })).toBeVisible();
  await current.getByRole("button", { name: "Keep this computer", exact: true }).click();
  await confirmKeepComputer(page);
  await expect(current.getByText("Saved on this device", { exact: true })).toBeVisible();
  await library.getByRole("button", { name: "Close", exact: true }).click();

  await configureNewComputer(page, "node", "Node.js");
  await page.getByRole("radio", { name: "Saved on this device", exact: true }).check();
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect(page).toHaveURL(url => {
    const id = url.searchParams.get("computer");
    return id !== null && id !== firstId;
  }, { timeout: 240_000 });
  const secondId = new URL(page.url()).searchParams.get("computer");
  await waitForComputerBootInput(page);
  await libraryButton.click();
  await expect(library.getByText("Base Shell", { exact: true })).toHaveCount(2);
  await expect(library.getByText("Saved on this device", { exact: true })).toHaveCount(2);
  await expect(library.getByText("Current computer", { exact: true })).toHaveCount(1);
  await expect(current).toHaveCount(1);
  await expect(current).toHaveAttribute("data-computer-id", secondId!);
  await expect(current.getByText("Current computer", { exact: true })).toBeVisible();
});
