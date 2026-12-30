/**
 * Print the PHP artifacts and base rootfs image the PHPT VFS image composes,
 * as the JSON `xtask php-test stage --runtime` reads:
 * `{phpPath, phpFpmPath?, extensions: {name: path}, icuData?, rootfsPath}`.
 *
 * WHY TypeScript: the artifacts come from the TypeScript binary resolver
 * (host/src/shared/binary-resolver.ts, through scripts/php-test-runtime.ts), which
 * the Rust stager cannot call. Removal condition: the binary resolver moves
 * to Rust (campaign R); then `xtask php-test stage` resolves these itself.
 */
import { join, resolve } from "node:path";
import { findRepoRoot, tryResolveBinary } from "../host/src/shared/binary-resolver";
import { resolvePhpTestRuntime } from "./php-test-runtime";

const repoRoot = findRepoRoot();
const { phpPath, phpFpmPath, extensions, icuData } = resolvePhpTestRuntime(repoRoot);
const rootfsPath = process.env.ROOTFS_VFS ?? tryResolveBinary("rootfs.kandelo-disk") ??
  tryResolveBinary("programs/rootfs.kandelo-disk") ?? join(repoRoot, "host/wasm/rootfs.kandelo-disk");
process.stdout.write(`${JSON.stringify({
  phpPath: resolve(phpPath),
  ...(phpFpmPath === undefined ? {} : { phpFpmPath: resolve(phpFpmPath) }),
  extensions: Object.fromEntries(
    [...extensions].map(([name, path]) => [name, resolve(path)]),
  ),
  ...(icuData === undefined ? {} : { icuData: { ...icuData, hostPath: resolve(icuData.hostPath) } }),
  rootfsPath: resolve(rootfsPath),
}, null, 2)}\n`);
