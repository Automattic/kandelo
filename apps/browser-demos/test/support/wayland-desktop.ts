import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { resolveBinaries } from "../../../../host/src/shared/binary-resolver";
import { createShellDerivedImageFilesystem } from "../../../../images/vfs/scripts/package-shell-vfs-build";
import { writeVfsFile } from "../../../../images/vfs/scripts/vfs-image-helpers";
import type { Page } from "../../playwright-test";
import { gotoApp } from "./kandelo-computer";

export async function bootWaylandDesktop(
  page: Page,
  baseURL: string | undefined,
  outputPath: (filename: string) => string,
): Promise<void> {
  const filesystem = createShellDerivedImageFilesystem();
  const commands = ["wlcompositor.wasm", "wlclock.wasm", "wlpaint.wasm", "wlterm.wasm", "wldesktop"];
  const [shell, ...programs] = resolveBinaries([
    "programs/wasm32/shell.kandelo-disk",
    ...commands.map((command) => `programs/wasm32/wayland-demo/${command}`),
  ]).map((path) => new Uint8Array(readFileSync(path)));
  filesystem.loadImage(shell!);
  for (const [index, command] of commands.entries()) {
    filesystem.writeFile(`/usr/bin/${command.replace(".wasm", "")}`, programs[index]!, 0o755);
  }
  writeVfsFile(filesystem, "/etc/kandelo/demo.json", JSON.stringify({
    version: 1,
    defaultProfile: "wayland",
    profiles: {
      wayland: {
        identity: { title: "Wayland desktop", summary: "Wayland compositor and three clients", accent: "#3a7d7b", glyph: "W" },
        runtime: { features: ["kms", "evdev-input"], memoryGroup: { name: "display", memory: "512M", gpu: true } },
        display: { minWidth: 1920, minHeight: 1080 },
        init: { shellCommand: "/usr/bin/wldesktop" },
        presentation: {
          bootPrimary: "syslog", runningPrimary: ["kms", "terminal", "syslog"],
          terminalAccess: "drawer", internalsAccess: "drawer", hostPointer: true,
        },
      },
    },
  }));
  // The service worker fetches the computer image on its own network path.
  // Give it a real dev-server URL, as with the packaged images.
  const imagePath = outputPath("wayland-desktop.vfs");
  mkdirSync(dirname(imagePath), { recursive: true });
  writeFileSync(imagePath, await filesystem.saveImage());
  const imageUrl = new URL(`/@fs${imagePath}`, baseURL);
  const query = new URLSearchParams({ vfs: imageUrl.href, profile: "wayland" });
  await gotoApp(page, `/?${query}`);
}
