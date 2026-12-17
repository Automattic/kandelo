// WHY TypeScript: a Vite plugin. It runs in Node while Vite builds or serves
// the app and hands the browser plain data, so the browser never reads a
// manifest; the declarations come from Rust through manifest-entries.ts.
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite";
import { manifestEntries } from "../../../images/vfs/lib/manifest-entries";
import { browserMariadbWritableLayoutModuleSpecifier } from "../browser-module-contract.mjs";

const MODULE = browserMariadbWritableLayoutModuleSpecifier;
const RESOLVED = `\0${MODULE}`;
const manifest = fileURLToPath(new URL(
  "../../../images/vfs/manifests/products/mariadb-writable.kandelo-manifest",
  import.meta.url,
));

/** The MariaDB product's writable directories, from its image manifest. */
export function mariadbWritableLayout(): Plugin {
  return {
    name: "kandelo-mariadb-writable-layout",
    enforce: "pre",
    resolveId(source) {
      return source === MODULE ? RESOLVED : null;
    },
    load(id) {
      if (id !== RESOLVED) return null;
      this.addWatchFile(manifest);
      const directories = manifestEntries(manifest, "writable", { fresh: true }).map((entry) => {
        if (entry.kind !== "node" || entry.type !== "d" || entry.artifact) {
          throw new Error(`${entry.source} line ${entry.lineNumber}: the MariaDB writable layout must declare directories`);
        }
        return { path: entry.path, mode: entry.mode, uid: entry.uid, gid: entry.gid };
      });
      return `export const directories = ${JSON.stringify(directories)};\n`;
    },
  };
}
