import { expect, type FrameLocator } from "../../playwright-test";
import { gotoInPreview } from "./kandelo-computer";

/** Fill in the login form. WHY it waits for the focus: WordPress moves it to
 * the user name 200 ms after it drew the form. Before that, what a test types
 * into the password can land in the user name. */
export async function fillWordPressLogin(frame: FrameLocator): Promise<void> {
  await expect(frame.locator("#user_login")).toBeFocused({ timeout: 120_000 });
  await frame.locator("#user_login").fill("admin");
  await frame.locator("#user_pass").fill("password");
}

export async function loginToWordPress(frame: FrameLocator, appPrefix: string): Promise<void> {
  await gotoInPreview(frame, appPrefix, "wp-login.php");
  const form = frame.locator("#loginform");
  const dashboard = frame.getByRole("heading", { name: "Dashboard", exact: true });
  await expect(form.or(dashboard)).toBeVisible({ timeout: 120_000 });
  if (await dashboard.isVisible()) return;
  await fillWordPressLogin(frame);
  await frame.locator("#user_pass").press("Enter");
  await expect(dashboard).toBeVisible({ timeout: 180_000 });
}

/** What a request to WordPress' REST API must carry, from an admin page. WHY it
 * waits: the script that has it is at the end of the page, whose body is
 * visible before that arrives. */
export async function wordPressRestNonce(frame: FrameLocator): Promise<string> {
  let nonce: string | null = null;
  await expect.poll(async () => nonce = await frame.locator("body").evaluate(() => {
    const settings = (window as Window & { wpApiSettings?: { nonce?: string } }).wpApiSettings;
    const inline = document.querySelector("#wp-api-fetch-js-after")?.textContent ?? "";
    return settings?.nonce ?? /"nonce":"([^"]+)"/.exec(inline)?.[1] ?? null;
  }), { timeout: 120_000, message: "the page has WordPress' REST nonce" }).not.toBeNull();
  return nonce!;
}
