/** The shell demo's profile, launch and selection contracts, checked on the composed document. */
import { lstatSync, readFileSync } from "node:fs";
import { isDeepStrictEqual } from "node:util";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import {
  MAX_KANDELO_DEMO_CONFIG_BYTES,
  parseKandeloDemoConfig,
  resolveDemoInit,
  resolveDemoRequires,
  resolveDemoRuntime,
  validateKandeloDemoConfig,
} from "../../../web-libs/kandelo-session/src/demo-config";
import {
  partialShellSelection,
  readShellContractPackageNames,
  requireProfileRequirementsDeclared,
  type ShellSelection,
} from "./shell-selection";

const REGULAR_FILE_MODE = 0o100000;
const FILE_TYPE_MASK = 0o170000;
const EXECUTE_BITS = 0o111;

export function requireRegularInput(path: string, label: string): void {
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.isSymbolicLink()) {
    throw new Error(`${label} must be a regular non-symlink file: ${path}`);
  }
}

export function readRegularInput(path: string, label: string): Uint8Array {
  requireRegularInput(path, label);
  return new Uint8Array(readFileSync(path));
}

export function decodeUtf8(bytes: Uint8Array, label: string): string {
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch (error) {
    throw new Error(`${label} must contain valid UTF-8`, { cause: error });
  }
}

const SOURCE_ROOTFS_DEMO_COMMANDS = {
  "cage": {
    executable: "/usr/bin/cage",
    command: "LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/run/user/1000 FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf /usr/bin/cage -- /usr/bin/foot --config=/usr/share/kandelo/sway/foot.ini",
    memoryGroup: true,
  },
  // startx starts Xorg in the display group (/etc/X11/xinit/xserverrc); the
  // desktop's other programs have no grouped build and run as ordinary
  // processes.
  "lxde": {
    executable: "/usr/bin/startx",
    command: "startx",
    memoryGroup: true,
  },
  "sway": {
    executable: "/usr/bin/sway",
    command: "LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/run/user/1000 XDG_CONFIG_HOME=/usr/share/kandelo FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf /usr/bin/sway -c /usr/share/kandelo/sway/config",
    memoryGroup: true,
  },
  "sway-sfwbar": {
    executable: "/usr/bin/sway",
    command: "LIBSEAT_BACKEND=noop XDG_RUNTIME_DIR=/run/user/1000 XDG_CONFIG_HOME=/usr/share/kandelo FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf /usr/bin/sway -c /etc/xdg/sfwbar/sway.config",
    memoryGroup: true,
  },
  "dos-games": {
    executable: "/usr/bin/dos-play",
    command: "/usr/bin/dos-play keen1",
  },
  // The four standalone GL computers are grouped kgpu display machines
  // (Rust GPU slice 6 rulings H3 and H6): their programs link kandelo-gl.
  freeciv: {
    executable: "/usr/bin/freeciv-play",
    command: "/usr/bin/freeciv-play",
    memoryGroup: true,
  },
  love: {
    executable: "/usr/bin/love",
    command: "/usr/bin/love /usr/share/love/examples/pong",
  },
  // raylib-gallery and the examples it starts are OpenGL ES 3.0 programs
  // on kandelo-gl.
  raylib: {
    executable: "/usr/bin/raylib-gallery",
    command: "/usr/bin/raylib-gallery",
    memoryGroup: true,
  },
  doom: {
    executable: "/usr/bin/doom-launch",
    command: "/usr/bin/doom-launch",
  },
  modeset: {
    executable: "/usr/bin/modeset",
    command: "/usr/bin/modeset",
    memoryGroup: true,
  },
  quake: {
    executable: "/usr/bin/quake",
    command: "/usr/bin/quake",
  },
  // ScummVM runs grouped on kgpu; its engine plugins load through their
  // grouped variants (slice 7 Task 9).
  scummvm: {
    executable: "/usr/bin/scummvm",
    command: "/usr/bin/scummvm",
    memoryGroup: true,
  },
  "ffmpeg-fbdev": {
    executable: "/usr/bin/ffmpeg",
    command: "/usr/bin/ffmpeg -nostdin -re -f lavfi -i testsrc=duration=60:size=320x240:rate=10 -f lavfi -i sine=duration=60 -map 0:v -pix_fmt bgra -f fbdev /dev/fb0 -map 1:a -f oss /dev/dsp",
  },
  // This clip only needs format conversion. FFplay rebuilds its filter
  // graphs on every rewind, so a single filter thread avoids rebuilding
  // two worker pools. Its codec threads remain independently configured.
  "ffmpeg-video": {
    executable: "/usr/bin/ffplay",
    command: "/usr/bin/ffplay -filter_threads 1 -loop 0 /usr/share/big-buck-bunny.mp4",
  },
  ffplay: {
    executable: "/usr/bin/ffplay",
    command: "/usr/bin/ffplay -autoexit -f lavfi 'testsrc=duration=60:size=320x240:rate=10[out0];sine=duration=60[out1]'",
  },
} as const;

/**
 * Check the demo document a shell image carries against the browser's demo
 * contract and the shell's own profile pins.
 *
 * `xtask vfs-image build-shell` composes the document from the shell's
 * tracked base and profile overlay (tools/xtask/src/vfs_image_build/
 * shell_demo.rs), refusing overlay drift and filtering profiles to the
 * selection. This checks what it composed.
 *
 * WHY TypeScript: the checks read the document through the browser's own
 * validator and resolvers (`web-libs/kandelo-session`), so the build and
 * the browser judge it with one implementation. Removal condition: the demo
 * contract moves to Rust.
 *
 * Returns the profiles the image carries.
 */
export function checkShellDemoConfig(
  bytes: Uint8Array,
  selection: ShellSelection,
  profileOverlayPath: string,
): string[] {
  if (bytes.byteLength > MAX_KANDELO_DEMO_CONFIG_BYTES) {
    throw new Error(`shell demo config exceeds ${MAX_KANDELO_DEMO_CONFIG_BYTES} bytes`);
  }
  const config = parseKandeloDemoConfig(decodeUtf8(bytes, "shell demo config"));
  if (config === null) throw new Error("shell demo config has an unsupported version");
  validateKandeloDemoConfig(config);
  requireProfileRequirementsDeclared(config, readShellContractPackageNames());

  // The overlay holds exactly the image-owned profiles, each of which has a
  // launch command pinned below.
  const overlay = JSON.parse(decodeUtf8(
    readRegularInput(profileOverlayPath, "source-rootfs demo profile overlay"),
    "source-rootfs demo profile overlay",
  )) as { profiles?: Record<string, unknown> };
  const expectedProfileIds = Object.keys(SOURCE_ROOTFS_DEMO_COMMANDS).sort();
  const overlayProfileIds = Object.keys(overlay.profiles ?? {}).sort();
  if (!isDeepStrictEqual(overlayProfileIds, expectedProfileIds)) {
    throw new Error(
      "source-rootfs demo profile overlay must contain exactly the " +
        `image-owned profiles: ${expectedProfileIds.join(", ")}`,
    );
  }

  const included = Object.keys(config.profiles ?? {});
  const present = new Set(included);
  if (selection.kind === "canonical") {
    for (const id of [...expectedProfileIds, ...SOURCE_ROOTFS_KMS_PROFILES]) {
      if (!present.has(id)) throw new Error(`shell demo config has no ${id} profile`);
    }
  } else {
    for (const id of included) {
      const missing = resolveDemoRequires(config, id).filter((pkg) => !selection.packages.has(pkg));
      if (missing.length) {
        throw new Error(`partial shell keeps profile ${id} without ${missing.join(", ")}`);
      }
    }
  }
  for (const [id, expected] of Object.entries(SOURCE_ROOTFS_DEMO_COMMANDS)) {
    if (present.has(id) && "memoryGroup" in expected && resolveDemoRuntime(config, id).memoryGroup === undefined) {
      throw new Error(`source-rootfs profile ${id} must declare its memory group`);
    }
  }
  // A profile that draws on the KMS display must be pinned, so a later edit
  // that drops its feature is caught (Task 9 review M7). Adding a KMS
  // computer means adding it to the list.
  const pinned = new Set<string>(SOURCE_ROOTFS_KMS_PROFILES);
  for (const id of included) {
    if (resolveDemoRuntime(config, id).features.includes("kms") && !pinned.has(id)) {
      throw new Error(`source-rootfs profile ${id} draws on the KMS display but is not in `
        + `SOURCE_ROOTFS_KMS_PROFILES; pin it there`);
    }
  }
  for (const id of SOURCE_ROOTFS_KMS_PROFILES) {
    if (!present.has(id)) continue;
    const runtime = resolveDemoRuntime(config, id);
    if (!runtime.features.includes("kms") || !isDeepStrictEqual(runtime.memoryGroup, SOURCE_ROOTFS_DISPLAY_MEMORY_GROUP)) {
      throw new Error(`source-rootfs profile ${id} must draw on the KMS display in the image's display group `
        + `(the kms feature and memoryGroup ${JSON.stringify(SOURCE_ROOTFS_DISPLAY_MEMORY_GROUP)})`);
    }
  }
  return included;
}

/**
 * The one memory group the shell image's KMS computers declare: the group
 * the machine's GPU serves. Every KMS profile declares the same group, so a
 * computer booted from any profile of the image starts its KMS Activities
 * in it (`machineMemoryGroup`, machine-display.ts). 512M is the budget the
 * image's desktops are sized for.
 */
export const SOURCE_ROOTFS_DISPLAY_MEMORY_GROUP = { name: "display", memory: "512M", gpu: true } as const;

/**
 * The shell image's KMS computers (Rust GPU slice 6 rulings H3, H6; slice 7
 * J2 and J6): their programs link the kgpu driver, which serves only the
 * members of the memory group the GPU serves, so composition refuses a
 * profile here that does not draw on the KMS display or does not declare
 * the image's display group. Every computer is a kgpu display machine (the Rust GPU switch). sdl2's
 * profile is in the package-owned base, the others in the image overlay;
 * both are checked.
 *
 * WHY a list and not the profiles' own `kms` feature: the pin exists to
 * catch a profile that lost that feature, which a set derived from it would
 * silently drop. Composition also refuses a `kms` profile missing from the
 * list, so a new KMS computer cannot skip the pin. Nor can it come from the
 * packages: the ffmpeg-fbdev profile requires the ffmpeg package, which
 * links the kgpu driver for ffplay, yet runs ffmpeg on /dev/fb0 as an
 * ordinary machine.
 */
export const SOURCE_ROOTFS_KMS_PROFILES = [
  "freeciv", "modeset", "scummvm", "sdl2", "love", "raylib", "ffplay", "ffmpeg-video", "cage", "lxde", "sway", "sway-sfwbar",
] as const;

export function requireOwnedDemoCommands(
  fs: VfsImageFilesystem,
  demoBytes: Uint8Array,
  includedProfiles: ReadonlySet<string>,
): void {
  const config = parseKandeloDemoConfig(
    decodeUtf8(demoBytes, "composed demo config"),
  );
  if (config === null) {
    throw new Error("composed demo config has an unsupported version");
  }
  for (const [profileId, expected] of Object.entries(
    SOURCE_ROOTFS_DEMO_COMMANDS,
  )) {
    // A partial shell leaves out profiles whose packages it lacks; those it
    // keeps are held to the same check as the canonical shell's.
    if (!includedProfiles.has(profileId)) continue;
    const init = resolveDemoInit(config, profileId);
    if (init === null || !("shellCommand" in init)
      || init.shellCommand !== expected.command) {
      throw new Error(
        `source-rootfs demo profile ${profileId} must launch ${expected.command}`,
      );
    }
    const stat = fs.stat(expected.executable);
    if (
      (stat.mode & FILE_TYPE_MASK) !== REGULAR_FILE_MODE ||
      (stat.mode & EXECUTE_BITS) === 0
    ) {
      throw new Error(
        `source-rootfs demo profile ${profileId} does not own executable ${expected.executable}`,
      );
    }
  }
}

/**
 * Read `--selection <file>`: `{"schema": 1, "packages": [...]}`, every
 * package a partial shell carries (the rootfs base included). Written by
 * `xtask partial-image`; the canonical recipe never passes it.
 */
export function readShellSelectionFile(path: string): ShellSelection {
  const value: unknown = JSON.parse(decodeUtf8(readRegularInput(path, "shell selection"), path));
  const packages = (value as { packages?: unknown } | null)?.packages;
  if (
    (value as { schema?: unknown } | null)?.schema !== 1 ||
    !Array.isArray(packages) ||
    packages.some((name) => typeof name !== "string" || !/^[a-z0-9][a-z0-9._-]*$/.test(name))
  ) {
    throw new Error(`shell selection ${path} must be {"schema": 1, "packages": [names]}`);
  }
  return partialShellSelection(packages as string[]);
}
