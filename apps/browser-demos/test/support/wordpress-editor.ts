import { expect, type FrameLocator } from "../../playwright-test";

export async function expectWordPressEditor(frame: FrameLocator): Promise<void> {
  await expect(frame.locator("body.wp-admin")).toBeVisible({ timeout: 180_000 });
  await expect(frame.locator(".block-editor-no-js")).toBeHidden({ timeout: 120_000 });
  const canvas = frame.frameLocator('iframe[name="editor-canvas"]');
  await expect(canvas.getByRole("textbox", { name: "Add title", exact: true }))
    .toBeVisible({ timeout: 120_000 });
  await expect.poll(() => frame.locator('link[rel="stylesheet"]').evaluateAll(async links => {
    for (const link of links as HTMLLinkElement[]) {
      const sheet = link.sheet;
      if (sheet === null) return false;
      if (sheet.cssRules.length > 0) continue;
      // WHY: WordPress 7.2 keeps deprecated style handles such as wp-nux and
      // wp-reusable-blocks as empty files. A sheet without rules passes only
      // when its file has none either, so a truncated or failed load still fails.
      const source = await (await fetch(link.href)).text();
      if (source.replace(/\/\*[\s\S]*?\*\//g, "").trim() !== "") return false;
    }
    return true;
  }), {
    timeout: 120_000,
    message: "WordPress editor stylesheets must load and contain the CSS rules their files define",
  }).toBe(true);
}

export async function publishWordPressPost(frame: FrameLocator, title: string): Promise<number> {
  const page = frame.owner().page();
  const welcome = frame.getByRole("dialog", { name: "Welcome to the editor" });
  const dismiss = async () => {
    try {
      await welcome.press("Escape", { timeout: 5_000 });
    } catch (error) {
      // WordPress may replace the guide while editor preferences load.
      if (await welcome.isVisible()) throw error;
    }
  };
  let dismissing = Promise.resolve();
  await page.addLocatorHandler(welcome, () => dismissing = dismiss(), { noWaitAfter: true });
  try {
    await expectWordPressEditor(frame);
    const titleField = frame.frameLocator('iframe[name="editor-canvas"]')
      .getByRole("textbox", { name: "Add title", exact: true });
    const publish = frame.getByRole("button", { name: "Publish", exact: true });
    // Gutenberg can show the welcome dialog again while initializing preferences.
    // Its dismissal moves focus, so retry the entire edit if it interrupts typing.
    await expect(async () => {
      await titleField.click({ timeout: 5_000 });
      await titleField.press("ControlOrMeta+a", { timeout: 5_000 });
      await titleField.pressSequentially(title, { timeout: 5_000 });
      await expect(titleField).toHaveText(title, { timeout: 2_000 });
      await expect(publish).toBeEnabled({ timeout: 5_000 });
    }).toPass({ timeout: 60_000 });
    await publish.click({ timeout: 30_000 });
    const panel = frame.locator(".editor-post-publish-panel");
    await panel.getByRole("button", { name: "Publish", exact: true }).click({ timeout: 30_000 });
    await expect(panel).toContainText("is now live", { timeout: 120_000 });
  } finally {
    await page.removeLocatorHandler(welcome);
    // Removing the handler does not wait for one that runs. A test that closes
    // the page next would fail in it.
    await dismissing;
  }
  const postId = await frame.locator("body").evaluate(() => {
    const editor = (window as Window & {
      wp?: { data?: { select(store: string): { getCurrentPostId(): number; getCurrentPostAttribute(attribute: string): string } } };
    }).wp?.data?.select("core/editor");
    if (!editor || editor.getCurrentPostAttribute("status") !== "publish") {
      throw new Error("WordPress editor has not published its current post");
    }
    return editor.getCurrentPostId();
  });
  expect(Number.isSafeInteger(postId) && postId > 0).toBe(true);
  return postId;
}
