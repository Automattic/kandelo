import { expect, test, type Page } from '../playwright-test';
import { test as persistentTest } from './support/persistent-page';
import { writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { gotoComputer } from './support/kandelo-computer';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';
import { kmsDisplaySettled, kmsGeometry, modeBox, modePixels, modePixelToClient } from './support/kms-geometry';
const hostModule = '/@fs' + fileURLToPath(new URL('../../../web-libs/kandelo-session/src/kernel-host.ts', import.meta.url));
const canvas = (page: Page) => page.locator('.kcomputer-view-primary-slot:not(.is-hidden) canvas.kmodeset-canvas').first();
test.use({ headless: true });
for (const density of [1, 2])
    test.describe('KMS viewport authority at density' + density, () => {
        test.use({ viewport: { width: 1280, height: 900 }, deviceScaleFactor: density });
        for (const scale of [null, 1.5])
            test('canvas aspect cannot resize the ' + (scale === null ? 'native' : 'bitmap') + ' monitor', async ({ page }, testInfo) => {
                await page.goto('/trap-signal-test.html');
                await page.evaluate(async ({ hostModule, scale }) => {
                    const { ActiveComputer } = await import(/* @vite-ignore */ hostModule);
                    const viewport = document.createElement('div'), canvas = document.createElement('canvas');
                    viewport.style.cssText = 'width:1200px;height:750px;overflow:hidden';
                    canvas.style.cssText = 'width:1200px;height:750px';
                    canvas.width = 1920;
                    canvas.height = 1080;
                    viewport.append(canvas);
                    document.body.replaceChildren(viewport);
                    const sizes: any[] = [], options: any[] = [], physicalReports: any[] = [];
                    // The real observer is the physical authority, including engines whose
                    // device-pixel box differs from an emulated deviceScaleFactor product.
                    const physicalObserver = new ResizeObserver(entries => { for (const entry of entries) {
                        const dp = entry.devicePixelContentBoxSize?.[0];
                        physicalReports.push({ width: dp?.inlineSize ?? entry.contentRect.width * devicePixelRatio, height: dp?.blockSize ?? entry.contentRect.height * devicePixelRatio });
                    } });
                    physicalObserver.observe(viewport);
                    // The kgpu display's stats are the kernel's only per-pane input; the
                    // viewport never crosses to it.
                    const kernel = { kmsAttachStats: (...args: unknown[]) => { options.push(args.map(arg => typeof arg)); }, kmsSetDisplaySize: async (id: number, width: number, height: number, mm: unknown, grid?: unknown) => { sizes.push({ id, width, height, mm, grid }); return { mode: { width: Math.min(3840, Math.max(640, Math.round(width) & ~1)), height: Math.min(2160, Math.max(480, Math.round(height) & ~1)) } }; } };
                    const host = new ActiveComputer();
                    if (scale !== null)
                        host.setPresentation({ ...host.getPresentation(), displayScale: scale });
                    const display = new MessageChannel();
                    host.attachKernel(kernel, { displayPort: display.port1 });
                    host.attachKmsDisplay(canvas, 1, { displayViewport: viewport } as any);
                    const resized = (element: HTMLElement, width: number, height: number) => new Promise<void>(resolve => { const ro = new ResizeObserver(rows => { if (rows.some(r => r.target === element && Math.abs(r.contentRect.width - width) < .1 && Math.abs(r.contentRect.height - height) < .1)) {
                        ro.disconnect();
                        resolve();
                    } }); ro.observe(element); element.style.width = width + 'px'; element.style.height = height + 'px'; });
                    (globalThis as any).__viewportAuthority = { host, viewport, canvas, sizes, options, physicalReports, async backingChange() { canvas.width = 640; canvas.height = 480; await resized(canvas, 640, 480); }, async viewportChange() { await resized(viewport, 1240, 760); }, close() { physicalObserver.disconnect(); host.detachKernel(); display.port2.close(); } };
                }, { hostModule, scale });
                const expected = async (width: number, height: number) => scale === null ? await page.evaluate(() => (globalThis as any).__viewportAuthority.physicalReports.at(-1)) : { width: Math.min(3840, Math.max(640, Math.round(width / scale) & ~1)), height: Math.min(2160, Math.max(480, Math.round(height / scale) & ~1)) };
                await expect.poll(() => page.evaluate(() => (globalThis as any).__viewportAuthority.physicalReports.length)).toBeGreaterThan(0);
                const initial = await expected(1200, 750);
                await expect.poll(() => page.evaluate(() => (globalThis as any).__viewportAuthority.host.getKmsDisplaySize(1))).toEqual(initial);
                await page.evaluate(() => (globalThis as any).__viewportAuthority.backingChange());
                // A separate ResizeObserver's completed canvas-size report fences this
                // assertion. A fixed sleep could miss the wrong observer's late delivery.
                expect(await page.evaluate(() => (globalThis as any).__viewportAuthority.host.getKmsDisplaySize(1))).toEqual(initial);
                await page.evaluate(() => (globalThis as any).__viewportAuthority.viewportChange());
                await expect.poll(() => page.evaluate(() => (globalThis as any).__viewportAuthority.host.getKmsDisplaySize(1))).toEqual(await expected(1240, 760));
                const evidence = await page.evaluate(() => { const f = (globalThis as any).__viewportAuthority; return { sizes: f.sizes, workerOptions: f.options, physicalReports: f.physicalReports }; });
                expect(evidence.workerOptions.flat()).not.toContain('displayViewport');
                writeFileSync(testInfo.outputPath('viewport-authority.json'), JSON.stringify({ density, scale, ...evidence }, null, 2));
                await page.evaluate(() => (globalThis as any).__viewportAuthority.close());
            });
        persistentTest('normal Freeciv first presentation, cursor fit and menu clicks survive viewport resize', async ({ page, browser }, testInfo) => {
            test.setTimeout(360000);
            const errors: string[] = [];
            page.on('pageerror', e => errors.push(e.message));
            await installBrowserMemoryBoundaryProbe(page);
            // Observe the real containing viewport from its first layout. A
            // view switch during launch must not withdraw the selected mode;
            // checking only the final box would miss a transient dock resize.
            await page.addInitScript(() => {
                const rows: Array<{width:number;height:number}> = [];
                (globalThis as any).__startupViewportReports = rows;
                const mounted = new MutationObserver(() => {
                    const viewport = document.querySelector(".kmodeset-viewport");
                    if (!viewport) return;
                    mounted.disconnect();
                    const observer = new ResizeObserver(entries => {
                        for (const entry of entries) if (rows.length < 128) {
                            rows.push({width:entry.contentRect.width,height:entry.contentRect.height});
                        }
                    });
                    observer.observe(viewport);
                });
                mounted.observe(document, {childList:true,subtree:true});
            });
            try {
                await gotoComputer(page, 'freeciv');
                await expect(page.locator('.kdock-status-text')).toHaveAttribute('data-status', 'running', { timeout: 180000 });
                const demo = page.getByLabel('Computer views').getByRole('button', { name: 'Graphics', exact: true });
                if (await demo.getAttribute('aria-current') !== 'true')
                    await demo.click();
                await expect(canvas(page)).toBeVisible();
                await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 120000 });
                // Freeciv has a kgpu display (slice 7): the sink canvas
                // shows the mode letterboxed in a display-sized frame, and the
                // cursor is composited into that frame, not drawn on a canvas of
                // its own. Aims and samples go through the published geometry
                // (support/kms-geometry), as kandelo-freeciv.spec.ts does
                // (6b-8 review M8).
                const { mode } = await kmsGeometry(page);
                const startupViewportReports = await page.evaluate(() => (globalThis as any).__startupViewportReports as Array<{width:number;height:number}>);
                expect(startupViewportReports.length).toBeGreaterThan(0);
                for (const report of startupViewportReports) expect(report).toEqual(startupViewportReports[0]);
                const samples: any[] = [];
                const square = 32;
                const cursorSquare = (at: { x: number; y: number }) => modePixels(page, canvas(page), Math.round(at.x) - square / 2, Math.round(at.y) - square / 2, square, square);
                // The arrow's tip: the top left of the pixels that changed when
                // the pointer moved into the square, relative to its centre.
                const arrowTip = (before: number[], after: number[]) => {
                    const changed: [number, number][] = [];
                    for (let i = 0; i < before.length; i += 4)
                        if (Math.max(Math.abs(before[i]! - after[i]!), Math.abs(before[i + 1]! - after[i + 1]!), Math.abs(before[i + 2]! - after[i + 2]!)) > 24)
                            changed.push([(i / 4) % square - square / 2, Math.floor(i / 4 / square) - square / 2]);
                    return changed.length > 20 ? { x: Math.min(...changed.map(([x]) => x)), y: Math.min(...changed.map(([, y]) => y)) } : null;
                };
                const toClient = (x: number, y: number) => modePixelToClient(page, canvas(page), x, y);
                // First presentation: before any pointer motion, the shown frame
                // carries Freeciv's intro art under the aim point, not black.
                await kmsDisplaySettled(page);
                const firstShown = async () => (await cursorSquare({ x: mode.width * .35, y: mode.height * .70 })).filter((value, index) => index % 4 !== 3 && value > 16).length;
                await expect.poll(firstShown, { timeout: 30000 }).toBeGreaterThan(square * square);
                for (const viewport of [{ width: 1280, height: 900 }, { width: 900, height: 740 }, { width: 1440, height: 1000 }]) {
                    await page.setViewportSize(viewport);
                    // Layout completion, not a timer: the page's transitions have
                    // ended and the shown frame is the size the pane last reported.
                    await kmsDisplaySettled(page);
                    expect((await kmsGeometry(page)).mode).toEqual(mode);
                    const box = await modeBox(page);
                    expect(box.width).toBeGreaterThan(0);
                    expect(box.height).toBeGreaterThan(0);
                    // The display fits the Graphics viewport with the mode's aspect
                    // (9c review M2): the mode box is centred in the viewport region
                    // and fills one of its axes, within a pixel. A canvas left at an
                    // older CSS size fails here even though aims and samples, which
                    // go through the same geometry, would still agree.
                    const region = await page.getByRole('region', { name: 'Graphics viewport' }).evaluate(el => {
                        const r = el.getBoundingClientRect();
                        return { x: r.x + el.clientLeft, y: r.y + el.clientTop, width: el.clientWidth, height: el.clientHeight };
                    });
                    const fit = { box, region, mode };
                    expect(Math.abs(box.width / box.height - mode.width / mode.height), JSON.stringify(fit)).toBeLessThan(0.01);
                    expect(Math.min(Math.abs(box.width - region.width), Math.abs(box.height - region.height)), JSON.stringify(fit)).toBeLessThanOrEqual(1);
                    expect(box.width <= region.width + 1 && box.height <= region.height + 1, JSON.stringify(fit)).toBe(true);
                    expect(Math.abs(box.x + box.width / 2 - (region.x + region.width / 2)), JSON.stringify(fit)).toBeLessThanOrEqual(1);
                    expect(Math.abs(box.y + box.height / 2 - (region.y + region.height / 2)), JSON.stringify(fit)).toBeLessThanOrEqual(1);
                    const target = { x: mode.width * .35, y: mode.height * .70 };
                    // Read the square while the pointer is elsewhere, then move it in.
                    const away = await toClient(mode.width * .8, mode.height * .2);
                    await page.mouse.move(away.x, away.y);
                    // The canvas holds pixels only once a frame has been drawn into it:
                    // a first Chromium run read the square as all zeros while the pane
                    // already published the frame's geometry (Freeciv redraws only on
                    // damage; the cursor's motion composites the next frame). Wait for
                    // painted pixels, not a delay: colour, not alpha, since an opaque
                    // black frame is the state being waited out (9c review M2).
                    let before: number[] = [];
                    await expect.poll(async () => (before = await cursorSquare(target)).filter((_, index) => index % 4 !== 3).some(value => value > 16), { timeout: 15000 }).toBe(true);
                    const point = await toClient(target.x, target.y);
                    await page.mouse.move(point.x, point.y);
                    let tip: { x: number; y: number } | null = null;
                    await expect.poll(async () => (tip = arrowTip(before, await cursorSquare(target))) !== null, { timeout: 15000 }).toBe(true);
                    // The tip lands on the aimed mode pixel, within rounding.
                    if (Math.hypot(tip!.x, tip!.y) > 2)
                        writeFileSync(testInfo.outputPath('cursor-square-' + viewport.width + '.json'), JSON.stringify({ geometry: await kmsGeometry(page), target, point, away, before, after: await cursorSquare(target) }));
                    expect(Math.hypot(tip!.x, tip!.y), JSON.stringify(tip)).toBeLessThanOrEqual(2);
                    expect(await page.getByRole('region', { name: 'Graphics viewport' }).evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight)).toBe(true);
                    const title = async () => { const row = await modePixels(page, canvas(page), Math.round(mode.width / 2 - 25), Math.round(mode.height / 2 - 148), 100, 1); let light = 0; for (let i = 0; i < row.length; i += 4)
                        if (row[i]! > 220 && row[i + 1]! > 210 && row[i + 2]! > 180)
                            light++; return light / (row.length / 4) > .94; };
                    await expect.poll(title).toBe(false);
                    const menu = await toClient(mode.width - 100, mode.height - 55);
                    await page.mouse.click(menu.x, menu.y);
                    await expect.poll(title).toBe(true);
                    await page.keyboard.press('Escape');
                    await expect.poll(title).toBe(false);
                    samples.push({ viewport, box, target, tip });
                    await page.screenshot({ path: testInfo.outputPath('freeciv-' + viewport.width + 'x' + viewport.height + '.png'), scale: 'css' });
                }
                expect(await memoryBoundaryFailures(page)).toEqual([]);
                expect(errors).toEqual([]);
                writeFileSync(testInfo.outputPath('freeciv-viewport-result.json'), JSON.stringify({ density, engine: testInfo.project.name, version: browser.version(), mode, startupViewportReports, samples, scope: 'Real normal SDL client presentation and fitted cursor/menu/viewport functional checks. Headless, not native latency or map/gameplay semantic validation.' }, null, 2));
            }
            catch (error) {
                writeFileSync(testInfo.outputPath('failure.json'), JSON.stringify({ error: String(error instanceof Error ? error.stack : error), errors }, null, 2));
                throw error;
            }
        });
    });
