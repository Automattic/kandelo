import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { AUDIO_GROUP, DEVICE_GROUPS, INPUT_GROUP, VIDEO_GROUP } from "../../../host/test/support/device-groups";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/device-access.test.ts: a program of another
// user cannot open the devices of the person at the computer.
const DEVICES = [
  ["/dev/input/event0", INPUT_GROUP],
  ["/dev/input/event1", INPUT_GROUP],
  ["/dev/input/mice", INPUT_GROUP],
  ["/dev/kandelo/clipboard", INPUT_GROUP],
  ["/dev/fb0", VIDEO_GROUP],
  ["/dev/dri/card0", VIDEO_GROUP],
  ["/dev/dsp", AUDIO_GROUP],
] as const;

let fixture: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/device-access.c", import.meta.url));
});
test.afterAll(() => fixture?.cleanup());

test("the devices of the person at the computer open for their groups only", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/device-access", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__devices_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__devices_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const url = (path: string) => new URL(`/@fs${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
  const results = await page.evaluate(async ({ urls, devices, groups }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ urls.computer);
    const { hostKeyPress } = await import(/* @vite-ignore */ urls.input);
    let out = "", ready = () => {};
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => {
        out += new TextDecoder().decode(data);
        if (out.includes("READY")) ready();
      },
    });
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__devices_image")).arrayBuffer()),
      kernel: await (await fetch("/__devices_kernel")).arrayBuffer(),
    });
    try {
      const run = async (device: string, options: object) => {
        out = "";
        const isReady = new Promise<void>((resolve) => { ready = resolve; });
        const { exit } = await kernel.spawn("/bin/device-access", ["device-access", device], options);
        await Promise.race([isReady, exit]);
        if (out.includes("READY")) {
          if (device === "/dev/input/event0") internals(kernel).reportInput(hostKeyPress("KeyA", true));
          if (device === "/dev/kandelo/clipboard") await internals(kernel).offerClipboardText("pasted password");
        }
        return `${await exit} ${out}`;
      };
      const results: string[][] = [];
      for (const [device, group] of devices) {
        results.push([
          await run(device, { uid: 33, gid: 33, groups: groups.filter((other) => other !== group) }),
          await run(device, { uid: 1000, gid: 1000, groups }),
        ]);
      }
      return results;
    } finally {
      await kernel.destroy();
    }
  }, {
    urls: { computer: url("../../../host/src/owner/browser/computer.ts"), input: url("../../../host/src/input/host-input.ts") },
    devices: DEVICES, groups: DEVICE_GROUPS,
  });
  const gives = ["key 30:1\n", "", "", "text pasted password\n", "holds the screen\n", "holds the display\n", "plays\n"];
  expect(results).toEqual(DEVICES.map(([, group], index) => [
    `0 0:${group} 660 access=0 Permission denied\n`,
    `0 0:${group} 660 access=1 opened\nREADY\n${gives[index]}`,
  ]));
});

test("whoever starts a computer can open the devices to everyone", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/device-access", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__devices_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__devices_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const results = await page.evaluate(async (url) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ url);
    const results: string[] = [];
    for (const deviceAccess of ["everyone", "groups", undefined]) {
      let out = "";
      const computer = new BrowserComputer({
        ...(deviceAccess && { deviceAccess }),
        onStdout: (_pid: number, data: Uint8Array) => { out += new TextDecoder().decode(data); },
      });
      try {
        await computer.start({
          from: new Uint8Array(await (await fetch("/__devices_image")).arrayBuffer()),
          kernel: await (await fetch("/__devices_kernel")).arrayBuffer(),
        });
        const { exit } = await computer.spawn("/bin/device-access", ["device-access", "/dev/fb0"], { uid: 33, gid: 33 });
        await exit;
        results.push(out.split(" ")[1]!);
      } finally {
        await computer.destroy();
      }
    }
    return results;
  }, new URL(`/@fs${module}`, baseURL).href);
  expect(results).toEqual(["666", "660", "660"]);
});
