import { resolve } from "node:path";

/**
 * Repository-owned aliases shared by Vite and the browser input scanner.
 *
 * WHY: the input scanner decides which package archives CI must materialize.
 * If it maintains a second alias list, a new Vite alias can make the product
 * import package bytes that the scanner never sees.
 */
export function browserRepositoryAliases(repoRoot) {
  return Object.freeze({
    "@host": resolve(repoRoot, "host", "src"),
  });
}

/**
 * Virtual modules whose bytes are supplied outside the JavaScript graph.
 * Callers must bind every discovered capability to either a local build or a
 * fetchable package; recognizing an alias alone is not proof that its bytes
 * exist.
 */
export const browserKernelModuleSpecifier = "@kernel-wasm";
export const browserRootfsModuleSpecifier = "@rootfs-vfs";
/**
 * The wasm32 image-writer module (`crates/kandelo-image-module`) that
 * `KandeloImageFs` instantiates. The browser BUILDS its boot images with it
 * (`apps/browser-demos/lib/kernel-owned-boot.ts` installs its bytes once per
 * page), so a build that cannot supply it cannot boot a computer.
 */
export const browserImageModule32ModuleSpecifier = "@kandelo-image-module32-wasm";
export const browserPositionedImageModule32ModuleSpecifier = "@kandelo-image-module-positioned32-wasm";
/**
 * The wasm32 kgpu GPU executor (`crates/gpu-executor`) that a kgpu display
 * computer's GPU worker runs (Rust GPU slice 6 ruling H5). The app passes its
 * URL as `BrowserComputer`'s `gpuExecutorUrl`; the URL is the deployment's,
 * never an image's. A build that cannot supply it fails, as one without the
 * image module does, so a deployment never ships display computers it cannot
 * serve.
 */
export const browserGpuExecutor32ModuleSpecifier = "@kandelo-gpu-executor32-wasm";
export const browserPagesVfsProductsModuleSpecifier =
  "virtual:kandelo-pages-vfs-products";
export const browserPartialImageModuleSpecifier = "virtual:kandelo-partial-image";

export const browserTerminalFontsModuleSpecifier = "virtual:kandelo-terminal-fonts";
export const browserMariadbWritableLayoutModuleSpecifier =
  "virtual:kandelo-mariadb-writable-layout";

// These Vite data modules require no Kandelo package artifact. Partial-image
// metadata is optional in production, terminal fonts come from npm, and the
// MariaDB writable layout is read from a source manifest at build time.
export const browserNonArtifactDataModules = Object.freeze([
  browserPartialImageModuleSpecifier,
  browserTerminalFontsModuleSpecifier,
  browserMariadbWritableLayoutModuleSpecifier,
]);

export const browserVirtualModuleCapabilities = Object.freeze({
  [browserKernelModuleSpecifier]: "kernel-wasm",
  [browserImageModule32ModuleSpecifier]: "kandelo-image-module32-wasm",
  [browserPositionedImageModule32ModuleSpecifier]: "kandelo-image-module-positioned32-wasm",
  [browserGpuExecutor32ModuleSpecifier]: "kandelo-gpu-executor32-wasm",
  [browserPagesVfsProductsModuleSpecifier]: "pages-vfs-products",
  [browserRootfsModuleSpecifier]: "rootfs-vfs",
});
