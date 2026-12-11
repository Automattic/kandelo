import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { resolveBinary, withProgramIndexFreshness } from "../../../../host/src/binary-resolver";
import { createShellDerivedImageFilesystem } from "../../../../images/vfs/scripts/package-shell-vfs-build";
import { writeVfsFile } from "../../../../images/vfs/scripts/vfs-image-helpers";
import type { Page } from "../../playwright-test";
import { gotoApp } from "./kandelo-machine";

export async function bootWaylandDesktop(
  page: Page,
  baseURL: string | undefined,
  outputPath: (filename: string) => string,
): Promise<void> {
  const filesystem = createShellDerivedImageFilesystem();
  withProgramIndexFreshness(() => {
    filesystem.loadImage(new Uint8Array(readFileSync(resolveBinary("programs/wasm32/shell.kandelo-disk"))));
    for (const command of ["wlcompositor", "wlclock", "wlpaint", "wlterm"]) {
      filesystem.writeFile(`/usr/bin/${command}`, new Uint8Array(readFileSync(
        resolveBinary(`programs/wasm32/wayland-demo/${command}.wasm`),
      )), 0o755);
    }
    filesystem.writeFile("/usr/bin/wldesktop", new Uint8Array(readFileSync(
      resolveBinary("programs/wasm32/wayland-demo/wldesktop"),
    )), 0o755);
  });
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
  // The service worker fetches the machine image on its own network path.
  // Give it a real dev-server URL, as with the packaged images.
  const imagePath = outputPath("wayland-desktop.vfs");
  mkdirSync(dirname(imagePath), { recursive: true });
  writeFileSync(imagePath, await filesystem.saveImage());
  const imageUrl = new URL(`/@fs${imagePath}`, baseURL);
  const query = new URLSearchParams({ vfs: imageUrl.href, profile: "wayland" });
  await gotoApp(page, `/?${query}`);
}
