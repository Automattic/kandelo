import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a bootable VFS image for the Ruby + Roda + SQLite todo demo.
 *
 * This is a dedicated Ruby SERVER image, so — like the redis/mariadb server
 * demos — it is assembled on an empty filesystem with everything RESIDENT. It
 * deliberately does NOT layer the browser shell base: that base ships the
 * interpreters (ruby, python, node, …) as on-demand LAZY archives mounted at
 * /usr, and a lazy Ruby at /usr overlapping a resident Ruby server breaks the
 * browser's kernel-owned VFS restore (dinit then cannot find its service). For
 * a server, Ruby must be a resident binary, not a lazy one.
 *
 * Layout:
 *   /usr/bin/ruby              — the Kandelo Ruby build (sqlite3 gem linked in)
 *   /usr/lib/ruby/4.0.0/**     — Ruby standard library + the sqlite3 gem lib
 *   /usr/share/kandelo/ruby-todo/** — the Roda app (app.rb, server.rb, views/, vendor/)
 *
 * No dinit tree — the Ruby server is booted directly as pid 1 (see the
 * `init.program` boot in ruby-todo-demo.json / demo-config.ts). One
 * long-running process doesn't need a service manager, and dinit is ~2.4 MB
 * this image deliberately skips.
 *
 * Not Rails — see docs/superpowers/specs/2026-09-21-browser-ruby-todo-design.md.
 *
 * Produces: apps/browser-demos/public/ruby-todo-vfs.kandelo-disk
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import {
  saveImage,
  type VfsWasmArtifactPolicy,
} from "./vfs-image-helpers";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import { addDinitBaseSystemFiles } from "./dinit-image-helpers";
const REPO_ROOT = findRepoRoot();
const OUT_FILE = join(
  REPO_ROOT, "apps", "browser-demos", "public", "ruby-todo-vfs.kandelo-disk",
);
const APP_SRC = join(REPO_ROOT, "images", "vfs", "ruby-todo-app");
const RUBY_VFS_PATH = "/usr/bin/ruby";
const IMAGE_MAX_BYTES = 256 * 1024 * 1024;
const RUBY_WASM_ARTIFACT_POLICY = {
  path: RUBY_VFS_PATH,
  forkInstrumentation: "auto",
} as const satisfies VfsWasmArtifactPolicy;

export interface RubyTodoVfsImageBuildInputs {
  ruby: Uint8Array;
  /** Directory holding the extracted ruby-runtime (with a top-level usr/). */
  rubyRuntimeDir: string;
  /** Directory holding the app sources (app.rb, server.rb, views/, vendor/). */
  appDir: string;
  /** Exact /etc/services bytes (from images/rootfs/etc/services). */
  services?: Uint8Array;
  outputPath: string;
}

export async function buildRubyTodoVfsImage(
  inputs: RubyTodoVfsImageBuildInputs,
): Promise<void> {
  const fs = KandeloImageFs.create();
  // The growth ceiling the image declares. The kernel's export sizes the body
  // to the tree, so this is a recorded number, not reserved bytes.
  fs.setImageCapacity(IMAGE_MAX_BYTES);

  installProductManifest(fs, "ruby-todo#base", {
    ruby: inputs.ruby,
    "ruby-runtime": { root: inputs.rubyRuntimeDir },
    "todo-app": { root: inputs.appDir },
  });
  // The Ruby server boots directly and still needs the base account databases.
  addDinitBaseSystemFiles(fs, false, inputs.services);

  installProductManifest(fs, "ruby-todo#terminal");

  installProductManifest(fs, "ruby-todo#demo");

  installImageSessions(fs, "ruby-todo-vfs");
  await saveImage(fs, inputs.outputPath, {
    wasmArtifactPolicies: [RUBY_WASM_ARTIFACT_POLICY],
  });
}

async function main(): Promise<void> {
  const rubyRoot = process.env.WASM_POSIX_DEP_RUBY_DIR;
  const runtimeDir = process.env.RUBY_RUNTIME_DIR;
  if (!runtimeDir) {
    throw new Error("RUBY_RUNTIME_DIR must point at the extracted ruby-runtime");
  }
  await buildRubyTodoVfsImage({
    ruby: new Uint8Array(readFileSync(rubyRoot === undefined
      ? resolveBinary("programs/ruby/ruby.wasm")
      : join(rubyRoot, "ruby.wasm"))),
    rubyRuntimeDir: runtimeDir,
    appDir: APP_SRC,
    services: new Uint8Array(
      readFileSync(join(REPO_ROOT, "images", "rootfs", "etc", "services")),
    ),
    outputPath: process.argv[2] ?? OUT_FILE,
  });
}

const invokedPath = process.argv[1]
  ? pathToFileURL(resolve(process.argv[1])).href
  : "";
if (import.meta.url === invokedPath) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
