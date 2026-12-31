/**
 * Who may use the devices of the person at the computer. A program of another
 * user must not read what is typed or pasted, take the screen, or play sound.
 */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { hostKeyPress } from "../src/input/host-input";
import { DEVICE_GROUPS as DEVICE_GROUP_IDS } from "../src/generated/abi";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { AUDIO_GROUP, DEVICE_GROUPS, INPUT_GROUP, VIDEO_GROUP } from "./support/device-groups";

let fixture: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;
beforeAll(async () => {
  fixture = compileSdkFixture(new URL("./fixtures/device-access.c", import.meta.url));
  const files = KandeloImageFs.create();
  files.mkdir("/bin", 0o755);
  files.writeFile("/bin/device-access", readFileSync(fixture.programPath), 0o755);
  image = await files.saveImage();
}, 120_000);
afterAll(() => fixture?.cleanup());

/** Each device, the group that may open it, and what a program gets of it. */
const DEVICES = [
  ["/dev/input/event0", INPUT_GROUP, "key 30:1"],
  ["/dev/input/event1", INPUT_GROUP, ""],
  ["/dev/input/mice", INPUT_GROUP, ""],
  ["/dev/kandelo/clipboard", INPUT_GROUP, "text pasted password"],
  ["/dev/fb0", VIDEO_GROUP, "holds the screen"],
  ["/dev/dri/card0", VIDEO_GROUP, "holds the display"],
  ["/dev/dsp", AUDIO_GROUP, "plays"],
] as const;

async function run(device: string, options: { uid?: number; gid?: number; groups?: number[] }): Promise<string> {
  let out = "";
  let ready = () => {};
  const isReady = new Promise<void>((resolve) => { ready = resolve; });
  const host = new NodeComputer({
    onStdout: (_pid, data) => {
      out += new TextDecoder().decode(data);
      if (out.includes("READY")) ready();
    },
  });
  try {
    await host.start({ from: image });
    const { exit } = await host.spawn("/bin/device-access", ["device-access", device], options);
    await Promise.race([isReady, exit]);
    if (out.includes("READY")) {
      if (device === "/dev/input/event0") internals(host).reportInput(hostKeyPress("KeyA", true));
      if (device === "/dev/kandelo/clipboard") {
        expect(await internals(host).offerClipboardText("pasted password")).toMatchObject({ ok: true });
      }
    }
    expect(await exit, out).toBe(0);
    return out;
  } finally {
    await host.destroy().catch(() => {});
  }
}

describe.each(DEVICES)("%s", (device, group, gives) => {
  it("is closed to a user outside its group", async () => {
    // Every group but the right one.
    const groups = DEVICE_GROUPS.filter((other) => other !== group);
    expect(await run(device, { uid: 33, gid: 33, groups })).toBe(`0:${group} 660 access=0 Permission denied\n`);
  }, 60_000);

  it.each([
    ["a member of the group", { uid: 1000, gid: 1000, groups: DEVICE_GROUPS }],
    ["root", {}],
  ])("is open to %s", async (_who, options) => {
    const expected = `0:${group} 660 access=1 opened\nREADY\n${gives && `${gives}\n`}`;
    expect(await run(device, options)).toBe(expected);
  }, 60_000);
});

it("the base rootfs has the groups by the kernel's numbers, with the ordinary account in each", () => {
  const groups = readFileSync(new URL("../../images/rootfs/etc/group", import.meta.url), "utf8").split("\n");
  for (const [name, gid] of Object.entries(DEVICE_GROUP_IDS)) expect(groups).toContain(`${name}:x:${gid}:maker`);
});

it("root can open a device to everyone, and close it again, while the computer runs", async () => {
  let out = "";
  const host = new NodeComputer({ onStdout: (_pid, data) => { out += new TextDecoder().decode(data); } });
  try {
    await host.start({ from: image });
    const access = async (options: { uid?: number; gid?: number }, ...args: string[]) => {
      out = "";
      const { exit } = await host.spawn("/bin/device-access", ["device-access", "/dev/dsp", ...args], options);
      return [await exit, out];
    };
    const other = { uid: 33, gid: 33 };
    expect(await access(other, "666")).toEqual([1, "Operation not permitted\n"]);
    expect(await access({}, "666")).toEqual([0, ""]);
    expect(await access(other)).toEqual([0, `0:${AUDIO_GROUP} 666 access=1 opened\nREADY\nplays\n`]);
    expect(await access({}, "600")).toEqual([0, ""]);
    expect(await access(other)).toEqual([0, `0:${AUDIO_GROUP} 600 access=0 Permission denied\n`]);
  } finally {
    await host.destroy();
  }
}, 60_000);

it("a computer can start with the devices open to every program", async () => {
  let out = "";
  const host = new NodeComputer({
    deviceAccess: "everyone", onStdout: (_pid, data) => { out += new TextDecoder().decode(data); },
  });
  try {
    await host.start({ from: image });
    const { exit } = await host.spawn("/bin/device-access", ["device-access", "/dev/dsp"], { uid: 33, gid: 33 });
    expect([await exit, out]).toEqual([0, `0:${AUDIO_GROUP} 666 access=1 opened\nREADY\nplays\n`]);
  } finally {
    await host.destroy();
  }
}, 60_000);

it("there are only two answers to who may open the devices", () => {
  expect(() => new NodeComputer({ deviceAccess: "all" as "everyone" }))
    .toThrow('deviceAccess is "groups" or "everyone", not "all"');
});

it("the render node is open to everyone, because it shows nothing", async () => {
  expect(await run("/dev/dri/renderD128", { uid: 33, gid: 33 })).toContain("666 access=1 opened\n");
}, 60_000);
