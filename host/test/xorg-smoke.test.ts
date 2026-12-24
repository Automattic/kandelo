/**
 * The X.Org server starts on a Kandelo display machine, unmodified programs
 * connect to it, and it finds its devices the way it does elsewhere.
 *
 * What Node shows: the server loads its modules, opens /dev/dri/card0 with
 * the modesetting driver, starts glamor on the GL driver (the GPU worker is
 * the WebGL 2 test double, so shaders compile but nothing is drawn), finds
 * the keyboard and pointer through udev, compiles a keymap with xkbcomp in a
 * child process, and serves clients over its Unix socket. The browser spec
 * shows pixels.
 */
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { guestFile, startX, type XSession } from "./support/x11-session";

describe("the X server", () => {
  let x: XSession;
  const log = () => x.readFile("/var/log/Xorg.0.log");
  beforeAll(async () => {
    x = await startX([
      guestFile("/usr/bin/xset", "programs/xset.wasm"),
      guestFile("/usr/bin/xprop", "programs/xprop.wasm"),
      guestFile("/usr/bin/xrandr", "programs/xrandr.wasm"),
      guestFile("/usr/bin/xev", "programs/xev.wasm"),
    ]);
    let exited: number | undefined;
    void x.server.exit.then((status) => { exited = status; });
    for (const deadline = Date.now() + 60_000; ;) {
      const { status } = await x.run("/usr/bin/xset", ["q"]);
      if (status === 0) return;
      if (exited !== undefined || Date.now() > deadline) {
        throw new Error(`Xorg is not answering (exit ${exited})\n${x.err().slice(-6000)}\n${(await log()).slice(-6000)}`);
      }
    }
  }, 120_000);
  afterAll(async () => { await x?.close(); });

  it("draws with glamor through the modesetting driver", async () => {
    expect(await log()).toMatch(/glamor X acceleration enabled/);
  });

  it("offers the display's mode through RandR", async () => {
    const { stdout } = await x.run("/usr/bin/xrandr", []);
    expect(stdout).toMatch(/current 1024 x 768/);
  });

  it("finds the keyboard and pointer through udev", async () => {
    expect(await log()).toMatch(/Using input driver 'libinput'/);
  });

  it("compiles the keymap with xkbcomp", async () => {
    expect(await log()).toMatch(/Option "xkb_rules" "evdev"/);
    expect(await log()).not.toMatch(/Failed to (load|compile) (keymap|XKB)/i);
  });

  it("maps a client's window and sends it the keyboard and pointer", async () => {
    const xev = await x.start("/usr/bin/xev", ["-geometry", "400x300+0+0"]);
    const seen = async (what: RegExp, act: () => void = () => {}) => {
      for (const deadline = Date.now() + 20_000; !what.test(xev.stdout());) {
        if (Date.now() > deadline) throw new Error(`xev never reported ${what}\n${xev.stdout().slice(-3000)}\n${x.err().slice(-2000)}`);
        act();
        await x.run("/usr/bin/xset", ["q"]);
      }
    };
    await seen(/MapNotify event/);
    // The pointer starts at the centre; from the corner, 100,100 is in the
    // window. X gives focus to the window under the pointer.
    x.move(-2000, -2000);
    x.move(100, 100);
    await seen(/MotionNotify event[^]*root:\(\d+,\d+\)/, () => x.move(1, 1));
    x.press(0x110);
    await seen(/ButtonPress event[^]*button 1/);
    x.press(30);
    await seen(/KeyPress event[^]*keysym 0x61, a/);
  }, 90_000);
});
