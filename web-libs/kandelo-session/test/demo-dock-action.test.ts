import { describe, expect, it, vi } from "vitest";
import {
  parseKandeloDemoConfig,
  resolveDemoDockActions,
  validateKandeloDemoConfig,
  type DemoDockCommandConfig,
} from "../src/demo-config";
import {
  dockActionProgramName,
  followShellOutput,
  dockActionProgress,
  runDemoDockAction,
  shellCommandEchoed,
  shellPromptReturned,
  type DockActionPhase,
} from "../src/demo-dock-action";
import type { ActiveComputer } from "../src/kernel-host";

const ACTION: DemoDockCommandConfig = {
  id: "play",
  label: "Play the bundled game",
  restart: "/usr/local/bin/play",
};

function config(dockActions: unknown) {
  const parsed = parseKandeloDemoConfig(JSON.stringify({
    version: 1,
    profiles: { computer: { dockActions } },
  }));
  if (parsed === null) throw new Error("fixture did not parse");
  return parsed;
}

describe("image-owned dock actions", () => {
  it("resolves declared actions in order", () => {
    const actions = [
      { ...ACTION, description: "Fetch it, then run it" },
      { id: "other", label: "Other", restart: "/usr/local/bin/other" },
    ];
    expect(resolveDemoDockActions(config(actions), "computer")).toEqual(actions);
  });

  it("resolves to no actions when a profile declares none", () => {
    const parsed = parseKandeloDemoConfig(JSON.stringify({
      version: 1,
      profiles: { computer: {} },
    }));
    expect(resolveDemoDockActions(parsed!, "computer")).toEqual([]);
  });

  it.each([
    ["not an array", { play: ACTION }, /must be an array/],
    ["missing restart", [{ id: "play", label: "Play" }], /restart/],
    ["empty label", [{ ...ACTION, label: "" }], /label/],
    ["duplicate ids", [ACTION, ACTION], /duplicate dock action id: play/],
    [
      "too many actions",
      Array.from({ length: 5 }, (_, i) => ({ ...ACTION, id: `a${i}` })),
      /at most 4/,
    ],
  ])("rejects %s when the image is validated", (_name, actions, message) => {
    expect(() => validateKandeloDemoConfig(config(actions))).toThrow(message);
  });

  it("resolves a menu action with runnable and unavailable entries", () => {
    const menu = {
      id: "games",
      label: "More games",
      menu: [
        { id: "a", label: "Game A", detail: "12 MB", restart: "/usr/local/bin/play a" },
        { id: "b", label: "Game B", unavailable: "needs a codec this build leaves out" },
      ],
    };
    expect(resolveDemoDockActions(config([ACTION, menu]), "computer")).toEqual([ACTION, menu]);
  });

  it.each([
    ["both restart and menu", [{ ...ACTION, menu: [{ id: "a", label: "A", restart: "x" }] }], /exactly one of restart or menu/],
    ["an empty menu", [{ id: "m", label: "M", menu: [] }], /non-empty array/],
    [
      "an entry with neither command nor reason",
      [{ id: "m", label: "M", menu: [{ id: "a", label: "A" }] }],
      /exactly one of restart or unavailable/,
    ],
    [
      "duplicate entry ids",
      [{ id: "m", label: "M", menu: [{ id: "a", label: "A", restart: "x" }, { id: "a", label: "B", restart: "y" }] }],
      /duplicate menu entry id: a/,
    ],
  ])("rejects a menu with %s", (_name, actions, message) => {
    expect(() => validateKandeloDemoConfig(config(actions))).toThrow(message);
  });

  it("rejects dockActions declared outside a profile", () => {
    const parsed = parseKandeloDemoConfig(JSON.stringify({
      version: 1,
      dockActions: [ACTION],
    }));
    expect(() => validateKandeloDemoConfig(parsed!)).toThrow(/top level/);
  });
});

describe("runDemoDockAction", () => {
  // These actions draw on the framebuffer (the default), so each restart is
  // an ordinary command at the terminal's shell (the KMS path, which runs
  // it in the computer's memory group, is in computer-display.test.ts).
  const BASE_HOST = {};
  it("does not interrupt TTY1 for an activity without its own stop handler", async () => {
    const interruptShellForeground = vi.fn(async () => {});
    const host = { ...BASE_HOST, interruptShellForeground } as unknown as ActiveComputer;
    await expect(runDemoDockAction(host, ACTION, { terminalPath: "/dev/pts/3" })).rejects.toThrow("requires its own stop handler");
    expect(interruptShellForeground).not.toHaveBeenCalled();
  });

  it("follows the selected activity's terminal instead of TTY1", async () => {
    const close = vi.fn();
    const attachPty = vi.fn(async () => ({ onData: () => () => {}, close }));
    const host = { ...BASE_HOST, attachPty } as unknown as ActiveComputer;
    const stop = await followShellOutput(host, () => {}, "/dev/pts/3");
    expect(attachPty).toHaveBeenCalledWith("/dev/pts/3");
    stop();
    expect(close).toHaveBeenCalled();
  });
  it("keeps a menu command in the activity's owned terminal", async () => {
    const dispatchShellCommand = vi.fn(async () => {});
    const host = { ...BASE_HOST, dispatchShellCommand } as unknown as ActiveComputer;
    await runDemoDockAction(host, ACTION, { terminalPath: "/dev/pts/3", stop: async () => {} });
    expect(dispatchShellCommand).toHaveBeenCalledWith(ACTION.restart, expect.objectContaining({ path: "/dev/pts/3" }));
    expect(dispatchShellCommand).toHaveBeenCalledWith(ACTION.restart, expect.not.objectContaining({ memoryGroup: expect.anything() }));
  });
  it("interrupts the foreground program before dispatching the restart", async () => {
    const calls: string[] = [];
    const host = { ...BASE_HOST,
      interruptShellForeground: vi.fn(async () => { calls.push("interrupt"); }),
      dispatchShellCommand: vi.fn(async (command: string, opts) => {
        await opts?.beforeWrite?.();
        calls.push(command);
      }),
    } as unknown as ActiveComputer;
    const phases: DockActionPhase[] = [];

    await runDemoDockAction(host, ACTION, { onPhase: (p) => phases.push(p) });

    expect(calls).toEqual(["interrupt", "/usr/local/bin/play"]);
    expect(phases).toEqual(["stopping", "starting", "done"]);
  });

  it("uses the pane's stop instead of Ctrl+C when one is given", async () => {
    // A raw-mode terminal program takes Ctrl+C as a key, so the display
    // pane ends its device owner itself.
    const calls: string[] = [];
    const host = { ...BASE_HOST,
      interruptShellForeground: vi.fn(async () => { calls.push("interrupt"); }),
      dispatchShellCommand: vi.fn(async (command: string, opts) => {
        await opts?.beforeWrite?.();
        calls.push(command);
      }),
    } as unknown as ActiveComputer;

    await runDemoDockAction(host, ACTION, { stop: async () => { calls.push("stop"); } });

    expect(calls).toEqual(["stop", "/usr/local/bin/play"]);
  });

  it("does not dispatch when the foreground program never exits", async () => {
    const dispatchShellCommand = vi.fn(async () => {});
    const host = { ...BASE_HOST,
      interruptShellForeground: vi.fn(async () => {
        throw new Error("the foreground program did not exit");
      }),
      dispatchShellCommand,
    } as unknown as ActiveComputer;

    await expect(runDemoDockAction(host, ACTION)).rejects.toThrow(/did not exit/);
    expect(dispatchShellCommand).not.toHaveBeenCalled();
  });

  it("passes the stop timeout through to the interrupt", async () => {
    const interruptShellForeground = vi.fn(async () => {});
    const host = { ...BASE_HOST,
      interruptShellForeground,
      dispatchShellCommand: vi.fn(async () => {}),
    } as unknown as ActiveComputer;

    await runDemoDockAction(host, ACTION, { stopTimeoutMs: 1234 });

    expect(interruptShellForeground).toHaveBeenCalledWith({ timeoutMs: 1234 });
  });
});

describe("dock action progress", () => {
  const name = dockActionProgramName("/usr/local/bin/fetch-game --fast");

  it("names the program by the basename of the command's first word", () => {
    expect(name).toBe("fetch-game");
  });

  it("reports the program's latest status line and curl's percentage", () => {
    const output = "/usr/local/bin/fetch-game\r\n"
      + "fetch-game: Downloading the game...\r\n"
      + "#####                  7.5%\r##########          21.0%";
    expect(dockActionProgress(output, name)).toEqual({
      status: "Downloading the game...",
      percent: 21,
    });
  });

  it("drops the percentage when the next step starts", () => {
    const output = "fetch-game: Downloading...\r\n###### 100.0%\r\n"
      + "fetch-game: Verifying the download...\r\n";
    expect(dockActionProgress(output, name)).toEqual({
      status: "Verifying the download...",
      percent: null,
    });
  });

  it("ignores other programs' output and terminal escapes", () => {
    const output = "fetch-game: Starting...\r\n"
      + "\x1b[33mWARNING: joystick support missing\x1b[0m\r\n";
    expect(dockActionProgress(output, name)).toEqual({
      status: "Starting...",
      percent: null,
    });
  });

  it("detects the shell prompt returning after the command exits", () => {
    expect(shellPromptReturned("fetch-game: Download failed\r\nkandelo$ ")).toBe(true);
    expect(shellPromptReturned("fetch-game: Downloading...\r\n")).toBe(false);
  });

  it("ignores the previous prompt still arriving before command input", () => {
    expect(shellPromptReturned("ndelo$ ")).toBe(false);
    expect(shellPromptReturned("kandelo$ ")).toBe(false);
    expect(shellPromptReturned("\x1b[?2004hkandelo$ ")).toBe(false);
    expect(shellPromptReturned("ndelo$ /usr/bin/play\r\nkandelo$ ")).toBe(true);
  });

  it("waits for the replacement command echo before trusting a new prompt", () => {
    const command = "/usr/bin/scummvm-play mystery-house";
    const delayedPrompt = "\r\n\x1b[?2004hmaker@localhost:~$ ";
    expect(shellPromptReturned(delayedPrompt)).toBe(true);
    expect(shellCommandEchoed(delayedPrompt, command)).toBe(false);
    expect(shellCommandEchoed(delayedPrompt + command, command)).toBe(false);
    expect(shellCommandEchoed(delayedPrompt + command + "\r\n", command)).toBe(true);
  });

  it("does not mistake curl's progress bar for a root prompt", () => {
    expect(shellPromptReturned("fetch-game: Downloading...\r\n\r####      # ")).toBe(false);
    expect(shellPromptReturned("fetch-game: Downloading...\r\n######## ")).toBe(false);
    expect(shellPromptReturned("done\r\nroot@kandelo:/# ")).toBe(true);
  });
});
