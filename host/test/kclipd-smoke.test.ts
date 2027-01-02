/**
 * The clipboard agent kclipd in our real Sway, on Node, as the desktop's user:
 *
 *   offerClipboardText(text)
 *     → /dev/kandelo/clipboard → kclipd → ext_data_control_v1 → Sway
 *     → a window pastes the same text.
 *
 * A copy in a window takes the way back. kclipd never reports the host's own
 * text, and its log names lengths, never the text. While it runs, a window gets
 * Ctrl+Insert for a Mac's Cmd+C. When it is gone, an offer says so. The page's half, from key to host clipboard, is
 * apps/browser-demos/test/kandelo-sway-clipboard.spec.ts.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";
import type { ClipboardState } from "../src/owner/clipboard";
import { SESSION_MEMORY_GROUP, WLROOTS_ENV, compositorFiles, groupedProgram, sessionRootfs } from "./wlroots-session";
import { DEVICE_GROUPS } from "./support/device-groups";
import { hostKeyRecord } from "../src/input/host-input";
import { HOST_INPUT_WIRE } from "../src/generated/abi";

const { down: DOWN, meta: META, modifiersKnown: KNOWN, clipboardChord: CLIPBOARD_CHORD } = HOST_INPUT_WIRE.keyFlags;
// linux/input-event-codes.h
const KEY_C = 46, KEY_INSERT = 110;

const SIGTERM = 15;
const bytes = (path: string) => new Uint8Array(readFileSync(resolveBinary(path)));
/** The line with which the desktops' own configuration starts kclipd. */
const START_KCLIPD = readFileSync(
  new URL("../../packages/registry/wayland-demo/desktops/data/sway/config", import.meta.url), "utf8",
).match(/^exec .*kclipd$/m)![0];

const length = (text: string) => new TextEncoder().encode(text).length;

describe("kclipd in Sway", () => {
  it("carries text between the host and the windows, both ways", async () => {
    const printed = new Map<number, string>();
    let all = "", errors = "";
    const ended = new Set<number>();
    const states: ClipboardState[] = [];
    /** Called whenever a program prints something or ends. */
    let notice = () => {};
    const host = new NodeComputer({
      onStdout: (pid, data) => {
        const text = new TextDecoder().decode(data);
        all += text;
        printed.set(pid, (printed.get(pid) ?? "") + text);
        notice();
      },
      onStderr: (_pid, data) => { errors += new TextDecoder().decode(data); notice(); },
    }, {
      onProcessEvent: ({ kind, pid }) => {
        if (kind === "exit") ended.add(pid);
        notice();
      },
      onClipboardState: (state) => { states.push(state); notice(); },
    });
    const dump = () => `--- stdout ---\n${all}\n--- stderr ---\n${errors}`;
    /** Resolves once `found` finds something. */
    const until = <T>(what: string, found: () => T | null | undefined | false): Promise<T> => new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`no ${what}\n${dump()}`)), 60_000);
      notice = () => {
        const result = found();
        if (!result) return;
        clearTimeout(timer);
        resolve(result);
      };
      notice();
    });
    // The account of a login: not root, and in the groups of the devices.
    const user = { uid: 1000, gid: 1000, groups: DEVICE_GROUPS, memoryGroup: SESSION_MEMORY_GROUP };
    const window = (...args: string[]) => internals(host).spawn("/usr/bin/wlclip-test", ["wlclip-test", ...args],
      { ...user, env: [...WLROOTS_ENV, "WAYLAND_DISPLAY=wayland-1"] });
    const paste = async () => {
      const { pid, exit } = await window("paste");
      expect(await exit, dump()).toBe(0);
      return printed.get(pid)!;
    };

    try {
      await host.start({
        from: await sessionRootfs("sway", [
          ...compositorFiles("sway"),
          ...groupedProgram("/bin/sh", bytes("programs/dash.wasm")),
          ...groupedProgram("/usr/bin/wlclip-test", bytes("programs/wlclip-test.wasm")),
          { path: "/usr/bin/kclipd", bytes: bytes("programs/kclipd.wasm"), mode: 0o755 },
          { path: "/etc/sway/config", bytes: new TextEncoder().encode(`${START_KCLIPD}\n`), mode: 0o644 },
        ]),
      });
      expect(await internals(host).offerClipboardText("too early")).toEqual({ ok: false, reason: "no-agent" });
      const sway = await internals(host).spawn("/usr/bin/sway", ["sway"], { ...user, env: [...WLROOTS_ENV, "PATH=/usr/bin:/bin"] });
      void sway.exit.catch(() => {});
      // Sway offers ext_data_control_manager_v1, or kclipd would have ended.
      const agent = await until("KCLIPD_READY", () => [...printed].find(([, text]) => text.includes("KCLIPD_READY"))?.[0]);

      const fromHost = "erste Zeile\r\nGrüße, 漢字, 👩‍💻\n\tthird";
      const arrives = fromHost.replace("\r\n", "\n");
      expect(await internals(host).offerClipboardText(fromHost), dump()).toMatchObject({ ok: true });
      expect(await paste()).toContain(`CLIP_PASTED len=${length(arrives)} text=${arrives}`);

      // What kclipd itself put there is no copy of a window.
      expect(await internals(host).waitForGuestClipboardText({ timeoutMs: 300 }), dump())
        .toEqual({ ok: false, reason: "timeout" });
      expect(all).not.toContain("KCLIPD_COPIED");

      // The host waits before the copy, as the page does.
      const fromWindow = "kopiert: ñ, Ω\nsecond line";
      const copied = internals(host).waitForGuestClipboardText({ timeoutMs: 60_000 });
      const source = await window("copy", fromWindow);
      expect(await copied, dump()).toEqual({ ok: true, text: fromWindow });
      expect(await paste()).toContain(`text=${fromWindow}`);
      // Nobody has to be told of a copy that the host waited for.
      expect(states).toEqual([{ agent: true, copy: null }]);

      // One that it did not wait for, as from a menu: it hears that there is one.
      const menu = await window("copy", "from a menu");
      expect(await source.exit, dump()).toBe(0);
      await until("news of the copy", () => states.length > 1);
      expect(states.slice(1)).toEqual([{ agent: true, copy: 1 }]);
      expect(await internals(host).guestClipboardText()).toEqual({ ok: true, text: "from a menu" });
      await until("end of the offer", () => states.length > 2);
      expect(states.slice(2)).toEqual([{ agent: true, copy: null }]);

      // The next text of the host takes its place.
      expect(await internals(host).offerClipboardText("and back"), dump()).toMatchObject({ ok: true });
      expect(await menu.exit, dump()).toBe(0);
      expect(await paste()).toContain("text=and back");

      const keys = await window("keys", "2");
      const heard = (key: number, mods: string) => until(`key ${key} with ${mods}`,
        () => printed.get(keys.pid)?.includes(`CLIP_KEY key=${key} state=1 mods=${mods}\n`));
      const copyOnAMac = () => {
        for (const [flags, code, key] of [
          [DOWN | META | KNOWN, "MetaLeft", "Meta"],
          [DOWN | META | KNOWN | CLIPBOARD_CHORD, "KeyC", "c"],
          [KNOWN, "MetaLeft", "Meta"],
        ] as const) internals(host).reportInput(hostKeyRecord(flags, code, key));
      };
      await until("window for the keys", () => printed.get(keys.pid)?.includes("CLIP_KEYS_READY"));
      await until("focus of that window", () => printed.get(keys.pid)?.includes("CLIP_ENTER"));
      copyOnAMac();
      await heard(KEY_INSERT, "ctrl");

      const log = printed.get(agent)!;
      expect(log.match(/KCLIPD_COPIED len=\d+/g)).toEqual(
        [fromWindow, "from a menu"].map((text) => `KCLIPD_COPIED len=${length(text)}`));
      expect(log.match(/KCLIPD_OFFER seq=\d+ len=\d+/g)).toHaveLength(2);
      expect(log + errors).not.toMatch(/Zeile|kopiert|menu|and back/);

      expect(await internals(host).signalProcess(agent, SIGTERM)).toBe(true);
      await until("end of kclipd", () => ended.has(agent));
      expect(states.at(-1)).toEqual({ agent: false, copy: null });
      expect(await internals(host).offerClipboardText("nobody home")).toEqual({ ok: false, reason: "no-agent" });
      // Nobody shares the clipboard any more, so the keys are the desktop's.
      copyOnAMac();
      await heard(KEY_C, "super");
    } finally {
      await host.destroy();
    }
  }, 300_000);
});
