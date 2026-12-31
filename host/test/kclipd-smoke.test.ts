/**
 * Host clipboard paste, end to end on the Node host, minus the browser:
 *
 *   NodeComputer.offerClipboardText(text)
 *     → /dev/kandelo/clipboard → kclipd (programs/kclipd.c)
 *     → ext_data_control_v1 set_selection in wlcompositor
 *     → a Wayland client (wlclip-test paste) receives the offer and reads
 *       the same bytes through a pipe kclipd writes.
 *
 * The offer resolves only once kclipd has installed the selection, which is
 * what lets the browser deliver the user's paste chord afterwards. A later
 * in-desktop copy replaces kclipd's selection — and kclipd reports it back
 * (copy-out), which NodeComputer.waitForGuestClipboardText returns — and
 * a later host offer replaces that. kclipd's own selections are never
 * reported back. Skips if the binaries aren't built.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const kclipdBin = tryResolveBinary("programs/wayland-demo/kclipd.wasm");
const clipBin = tryResolveBinary("programs/wlclip-test.wasm");
const hasBinaries = !!compositorBin && !!kclipdBin && !!clipBin;

function loadBytes(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function waitFor(
  read: () => string,
  needle: string | RegExp,
  timeoutMs: number,
  context: () => string,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  const hit = () =>
    typeof needle === "string" ? read().includes(needle) : needle.test(read());
  while (Date.now() < deadline) {
    if (hit()) return;
    await new Promise((r) => setTimeout(r, 5));
  }
  throw new Error(`Timed out waiting for ${needle}.\n${context()}`);
}

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("kclipd — host clipboard into the Wayland selection", () => {
  it.skipIf(!hasBinaries)(
    "an offer becomes the selection a Wayland client pastes",
    async () => {
      const clipBytes = loadBytes(clipBin!);
      const byPid = new Map<number, string>();
      let all = "";
      let err = "";
      const host = new NodeComputer({
        onStdout: (pid, data) => {
          const text = new TextDecoder().decode(data);
          all += text;
          byPid.set(pid, (byPid.get(pid) ?? "") + text);
        },
        onStderr: (_pid, data) => { err += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${all}\n--- stderr ---\n${err}`;
      const paste = async (label: string): Promise<string> => {
        let pid = -1;
        const exit = host.spawn(clipBytes, ["wlclip-test", "paste"], {
          stdin: "open",
        }).then(({ pid: p, exit }) => { pid = p; return exit; });
        await waitFor(() => byPid.get(pid) ?? "", "CLIP_PASTED", 20_000, dump);
        expect(await exit, `${label}\n${dump()}`).toBe(0);
        return byPid.get(pid)!;
      };

      try {
        await host.start({ from: "host" });
        host.spawn(loadBytes(compositorBin!), ["wlcompositor"], {}).then(({ exit }) => exit).catch(() => {});
        await waitFor(() => all, "COMPOSITOR_UP", 20_000, dump);
        // kclipd finds the compositor the way the desktop's clients do.
        host.spawn(loadBytes(kclipdBin!), ["kclipd"], {
          env: ["XDG_RUNTIME_DIR=/tmp"],
        }).then(({ exit }) => exit).catch(() => {});
        await waitFor(() => all, "KCLIPD_READY", 20_000, dump);

        const hostText = "pasted from the host ✓";
        const offered = await internals(host).offerClipboardText(hostText);
        expect(offered, dump()).toEqual({ ok: true, seq: expect.any(Number) });
        // Installed through ext_data_control_v1, with the four text types.
        expect(all).toMatch(/SELECTION_SET via=ext-data-control mimes=4/);
        expect(all).toMatch(
          new RegExp(`KCLIPD_OFFER seq=${(offered as { seq: number }).seq} len=${
            new TextEncoder().encode(hostText).length}`),
        );
        // kclipd logs lengths, never the text.
        expect(all).not.toMatch(/KCLIPD[^\n]*pasted from the host/);

        const first = await paste("first paste");
        expect(first).toContain(
          `CLIP_PASTED len=${new TextEncoder().encode(hostText).length} text=${hostText}`,
        );

        // kclipd's own selection (the host text) is not a guest copy.
        expect(await internals(host).waitForGuestClipboardText({ timeoutMs: 300 }), dump())
          .toEqual({ ok: false, reason: "timeout" });
        expect(all).not.toContain("KCLIPD_COPIED");

        // An in-desktop copy replaces the host text, and copy-out hands it to
        // a host that started waiting before the copy (as the browser does on
        // the copy chord's keydown).
        const guestText = "copied in the guest ✓";
        const copiedOut = internals(host).waitForGuestClipboardText({ timeoutMs: 20_000 });
        host.spawn(clipBytes, ["wlclip-test", "copy", guestText], {}).then(({ exit }) => exit)
          .catch(() => {});
        await waitFor(() => all, "CLIP_COPY_SET", 20_000, dump);
        expect(await copiedOut, dump()).toEqual({ ok: true, text: guestText });
        expect(all).toContain(`KCLIPD_COPIED len=${new TextEncoder().encode(guestText).length}`);
        expect(all).not.toMatch(/KCLIPD[^\n]*copied in the guest/);
        expect(await paste("guest copy")).toContain(`text=${guestText}`);

        // ...and the next host offer replaces that.
        expect(await internals(host).offerClipboardText("second host text")).toEqual({
          ok: true,
          seq: expect.any(Number),
        });
        expect(await paste("second host offer")).toContain("text=second host text");
        // Still exactly one copy-out: the second host offer was not echoed.
        expect(all.match(/KCLIPD_COPIED/g)).toHaveLength(1);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    120_000,
  );
});
