import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/binary-resolver";
import type { LinuxInstance } from "../src/linux/engine";
import { nodeLinuxEngine } from "../src/linux/node-engine";
import { NodeKernelHost } from "../src/node-kernel-host";

const repo = findRepoRoot();
const partialDir = join(repo, "local-binaries/partial");
const partialPath = join(partialDir, "partial.json");
const manifest: { file: string; packages: string[] } | undefined = existsSync(partialPath)
  ? JSON.parse(readFileSync(partialPath, "utf8")) : undefined;
const kernel = tryResolveBinary("kernel.wasm");

it("runs Linux commands from the installed package and stops the instance on host destroy", async (context) => {
  if (!manifest?.packages.includes("linux-run") || !kernel) {
    context.skip("requires the prepared partial shell containing linux-run");
    return;
  }
  const { DistroFetchError, fetchDistro } = await import("unkernel/node");
  try {
    await Promise.all([fetchDistro("alpine"), fetchDistro("debian")]);
  } catch (error) {
    if (!(error instanceof DistroFetchError) || !error.offline) throw error;
    context.skip("an Alpine or Debian image is unavailable offline");
    return;
  }

  let stdout = "";
  let stderr = "";
  const instances: LinuxInstance[] = [];
  const host = new NodeKernelHost({
    maxTotalProcessMemoryBytes: 16 * 1024 ** 3,
    rootfsImage: readFileSync(join(partialDir, manifest.file)),
    linux: {
      engine: {
        async boot(...args) {
          const instance = await nodeLinuxEngine.boot(...args);
          instances.push(instance);
          return instance;
        },
      },
    },
    onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
    onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
  });
  await host.init(new Uint8Array(readFileSync(kernel)).buffer);
  const run = async (script: string, uid = 1000) => {
    const home = uid === 0 ? "/root" : "/home/maker";
    const process = await host.spawnFromVfs("/bin/bash", ["bash", "-c", script], {
      cwd: home, uid, gid: uid,
      env: ["PATH=/usr/local/bin:/usr/bin:/bin", "HOME=" + home],
      stdin: new Uint8Array(),
    });
    return process.exit;
  };
  try {
    expect(await run("linux-run uname -m </dev/null"), stderr).toBe(127);
    expect(stderr).toContain("linux-run --enable");
    expect(await run("linux-run --status; linux-run --list-distros")).toBe(0);
    expect(stdout).toContain("Linux consent: unset");
    expect(instances).toHaveLength(0);
    if (manifest.packages.includes("mandoc-browser-bundle") && manifest.packages.includes("linux-run-docs")) {
      expect(await run("MANPATH=/usr/share/man MANPAGER=cat man 1 linux-run"), stderr).toBe(0);
      expect(stdout).toContain("Run a Linux program");
    }

    const demo = readFileSync(join(repo, "apps/browser-demos/test/fixtures/linux-run-demo.sh"), "utf8");
    expect(await run("linux-run --enable || exit; cd /tmp || exit\n" + demo), stdout + "\n" + stderr).toBe(0);
    expect(stdout).toContain("demo: all checks passed");
    expect(instances).toHaveLength(1);
    expect(await run([
      "set -eu",
      ". /etc/profile.d/linux-run.sh",
      'test "$(command -v uname)" = /bin/uname',
      'test "$(readlink "$HOME/.local/share/linux-run/current")" = alpine',
      'test "$("$HOME/.local/share/linux-run/current/bin/uname" -m </dev/null)" = aarch64',
      'test "$(linux-run --distro debian grep "^ID=" /etc/os-release </dev/null)" = ID=debian',
      "linux-run --set-default debian",
      'test "$(readlink "$HOME/.local/share/linux-run/current")" = debian',
      'test "$(linux-run grep "^ID=" /etc/os-release </dev/null)" = ID=debian',
      "linux-run --distro alpine sudo sh -c 'echo saved-alpine > /etc/linux-run-check' </dev/null",
      "linux-run --distro alpine sh -c 'echo saved-home > \"$HOME/linux-run-check\"' </dev/null",
      "linux-run --distro alpine --shutdown",
      'test "$(stat -c %a "$HOME/.local/share/linux-run/alpine/disk.img")" = 600',
      "linux-run --distro debian test ! -e /etc/linux-run-check </dev/null",
      "linux-run --distro alpine grep -Fx saved-alpine /etc/linux-run-check </dev/null",
      "linux-run --distro alpine sh -c 'grep -Fx saved-home \"$HOME/linux-run-check\"' </dev/null",
      "linux-run --distro alpine --shutdown",
    ].join("\n")), stdout + "\n" + stderr).toBe(0);

    expect(await run("umask 077; echo root-secret > /root/linux-run-private", 0)).toBe(0);
    expect(await run([
      "set -eu",
      'test "$(linux-run pwd </dev/null)" = /home/maker',
      'test "$(cd /tmp; linux-run pwd </dev/null)" = /mnt/kandelo/tmp',
      "echo original > ~/linux-run-note",
      "linux-run vi -es /home/maker/linux-run-note -c 's/original/edited/' -c wq </dev/null",
      "grep -Fx edited ~/linux-run-note",
      'if linux-run sudo sh -c "id -u; cat /mnt/kandelo/root/linux-run-private" </dev/null > /tmp/linux-run-root.log 2>&1; then exit 1; fi',
      "grep -Fx 0 /tmp/linux-run-root.log",
      "grep -i 'permission denied' /tmp/linux-run-root.log",
      "linux-run sudo sh -c 'echo maker > /var/tmp/linux-run-maker-only' </dev/null",
    ].join("\n")), stdout + "\n" + stderr).toBe(0);
    expect(await run([
      "set -eu",
      "linux-run --enable",
      'test "$(linux-run --distro debian id -u </dev/null)" = 0',
      "linux-run --distro debian test ! -e /var/tmp/linux-run-maker-only </dev/null",
      "linux-run --distro debian cat /root/linux-run-private </dev/null | grep -Fx root-secret",
    ].join("\n"), 0), stdout + "\n" + stderr).toBe(0);
    expect(await run("linux-run cat /var/tmp/linux-run-maker-only </dev/null")).toBe(0);
    expect(await run(
      "linux-run sudo test ! -r /mnt/kandelo/root/.local/share/linux-run/debian/disk.img </dev/null",
    ), stdout + "\n" + stderr).toBe(0);
    expect(await run("linux-run --disable && linux-run uname -m </dev/null")).toBe(127);
  } finally {
    await host.destroy();
  }
  expect(instances).toHaveLength(4);
  for (const instance of instances) await expect(instance.exited).resolves.toBeDefined();
}, 240_000);
