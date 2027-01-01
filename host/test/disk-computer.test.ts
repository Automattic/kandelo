/** What the page reads from a computer's disk to learn what computer it is. */
import { expect, test } from "vitest";
import { readDiskComputer } from "../../apps/browser-demos/pages/kandelo/kernel-host/disk-computer";
import { KANDELO_DEMO_CONFIG_PATH, MAX_KANDELO_DEMO_CONFIG_BYTES, parseKandeloDemoConfig } from "../../web-libs/kandelo-session/src/demo-config";
import { EXPERIMENTAL_TERMINAL_SESSION_PATH, MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES, parseExperimentalTerminalSession } from "../../web-libs/kandelo-session/src/experimental-terminal-session";
import { MAX_DINIT_SERVICE_FILE_BYTES } from "../../web-libs/kandelo-session/src/dinit-boot-targets";

function fixture(oversized?: string, missing?: string) {
  const imageConfig = parseKandeloDemoConfig(JSON.stringify({ version: 1, defaultProfile: "probe",
    profiles: { probe: { init: { target: "boot" } } } }))!;
  const terminalSession = parseExperimentalTerminalSession(JSON.stringify({
    kind: "kandelo-experimental-terminal-session", version: 1,
    initial: { path: "/bin/true", argv: ["true"], uid: 0, gid: 0 },
  }));
  const files = new Map([
    [KANDELO_DEMO_CONFIG_PATH, JSON.stringify(imageConfig)],
    [EXPERIMENTAL_TERMINAL_SESSION_PATH, JSON.stringify(terminalSession)],
    ["/etc/dinit.d/boot", "depends-on = database\n"],
    ["/etc/dinit.d/database", "type = process\ncommand = /bin/true\n"],
  ]);
  const reads: { path: string; offset: number; length: number }[] = [];
  const kernel = {
    async statVfsPath(): Promise<never> { throw new Error("Only a first start looks at the terminal's programs"); },
    async readFileRangeFromVfs(path: string, offset: number, length: number) {
      reads.push({ path, offset, length });
      if (path === missing) return null;
      if (path === oversized) return new Uint8Array(length).fill(32);
      const text = files.get(path);
      return text === undefined ? null : new TextEncoder().encode(text).slice(offset, offset + length);
    },
  };
  return { kernel, reads, files, computer: { imageConfig, profileId: "probe", terminalSession,
    requiredServices: ["boot", "database"] } };
}

const read = ({ kernel }: ReturnType<typeof fixture>, firstStart = false) =>
  readDiskComputer(kernel as unknown as Parameters<typeof readDiskComputer>[0], { profileId: null, source: null }, firstStart);

test("the computer comes from bounded reads of its files", async () => {
  const subject = fixture();
  expect(await read(subject)).toEqual(subject.computer);
  expect(subject.reads).toEqual([
    { path: KANDELO_DEMO_CONFIG_PATH, offset: 0, length: MAX_KANDELO_DEMO_CONFIG_BYTES + 1 },
    { path: EXPERIMENTAL_TERMINAL_SESSION_PATH, offset: 0, length: MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES + 1 },
    { path: "/etc/dinit.d/boot", offset: 0, length: MAX_DINIT_SERVICE_FILE_BYTES + 1 },
    { path: "/etc/dinit.d/database", offset: 0, length: MAX_DINIT_SERVICE_FILE_BYTES + 1 },
  ]);
});

test("files exactly at each limit are read", async () => {
  const subject = fixture();
  for (const [path, limit] of [[KANDELO_DEMO_CONFIG_PATH, MAX_KANDELO_DEMO_CONFIG_BYTES],
    [EXPERIMENTAL_TERMINAL_SESSION_PATH, MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES],
    ["/etc/dinit.d/boot", MAX_DINIT_SERVICE_FILE_BYTES]] as const) {
    subject.files.set(path, subject.files.get(path)!.padEnd(limit, " "));
  }
  expect(await read(subject)).toEqual(subject.computer);
});

for (const path of [KANDELO_DEMO_CONFIG_PATH, EXPERIMENTAL_TERMINAL_SESSION_PATH, "/etc/dinit.d/boot"]) {
  test(`an oversized ${path} is refused before it is decoded`, async () => {
    const subject = fixture(path);
    await expect(read(subject)).rejects.toThrow("exceeds");
    expect(subject.reads.at(-1)?.path).toBe(path);
  });
}

test("a disk with no computer or a missing service is refused, and one with no terminal session is not", async () => {
  await expect(read(fixture(undefined, KANDELO_DEMO_CONFIG_PATH))).rejects.toThrow("does not describe a computer");
  await expect(read(fixture(undefined, "/etc/dinit.d/database"))).rejects.toThrow("dinit service is missing: database");
  expect((await read(fixture(undefined, EXPERIMENTAL_TERMINAL_SESSION_PATH))).terminalSession).toBeNull();
});
