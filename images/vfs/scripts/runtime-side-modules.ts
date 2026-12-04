/**
 * Install the library side modules that an image's programs load at run time.
 *
 * The resolver hands an image recipe `WASM_POSIX_DEP_RUNTIME_SIDE_MODULES`
 * (tools/xtask/src/runtime_side_modules.rs): one record for each
 * `[[side_modules]]` entry of a library that a package in the image's
 * dependency closure lists in `runtime_libraries`. Each record names the
 * library file, its installed guest path (`/usr/lib/libudev.so.1`) and its
 * grouped variant. This module installs the library at that path and the
 * variant at the library's content address
 * (`/usr/libexec/kandelo/memory-group/<sha256>/program.wasm`), where a
 * memory-group process's loader looks for it.
 *
 * WHY eager files: a library's outputs are not part of the package-mirror
 * projection that serves `kandelo-lazy:` members (only programs' are), so
 * there is no lazy URL for them yet. The bytes are small and counted in the
 * eager budget (packages/registry/shell/eager-budget.json).
 */
import { createHash } from 'node:crypto';
import { readFileSync, realpathSync } from 'node:fs';
import { isAbsolute, posix, resolve } from 'node:path';
import { readBuildInputs } from './read-build-inputs';
import { sharedMemoryProgramPath } from '../../../host/src/shared-memory-program';
import { ensureDirRecursive } from './vfs-image-helpers';
import type { KandeloImageFs } from '../lib/kandelo-image-fs';

export interface RuntimeSideModuleFile { path: string; bytes: number; sha256: string }
export interface RuntimeSideModule {
  packageName: string;
  guestPath: string;
  library: RuntimeSideModuleFile;
  variant: RuntimeSideModuleFile;
}

const MAX_BYTES = 512 * 1024 * 1024;
const sha = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
function fields(value: unknown, names: string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)
      || Object.keys(value).sort().join(',') !== [...names].sort().join(','))
    throw Error('Invalid run-time side-module metadata fields');
}
function file(value: unknown): RuntimeSideModuleFile {
  fields(value, ['path', 'bytes', 'sha256']);
  const { path, bytes } = value;
  if (typeof path !== 'string' || !isAbsolute(path) || resolve(path) !== path || realpathSync(path) !== path
      || !sha(value.sha256) || !Number.isSafeInteger(bytes) || Number(bytes) < 1 || Number(bytes) > MAX_BYTES)
    throw Error('Invalid run-time side-module file');
  return { path, bytes: Number(bytes), sha256: value.sha256 };
}

export function loadRuntimeSideModules(path: string, consumerPackage: string): readonly RuntimeSideModule[] {
  const metadata = readBuildInputs(path);
  fields(metadata, ['schema', 'kind', 'consumerPackage', 'modules']);
  if (metadata.schema !== 1 || metadata.kind !== 'kandelo-dependency-runtime-side-modules'
      || metadata.consumerPackage !== consumerPackage || !Array.isArray(metadata.modules) || metadata.modules.length > 4096)
    throw Error('Invalid run-time side-module handoff');
  return metadata.modules.map((module: unknown) => {
    fields(module, ['packageName', 'guestPath', 'library', 'variant']);
    const { packageName, guestPath } = module;
    if (typeof packageName !== 'string' || !/^[a-z0-9][a-z0-9._-]*$/.test(packageName)
        || typeof guestPath !== 'string' || !guestPath.startsWith('/') || posix.normalize(guestPath) !== guestPath
        || guestPath.endsWith('/') || /[\u0000-\u001f\u007f]/.test(guestPath))
      throw Error('Invalid run-time side module');
    return { packageName, guestPath, library: file(module.library), variant: file(module.variant) };
  });
}

function verifiedBytes(entry: RuntimeSideModuleFile): Uint8Array {
  const bytes = new Uint8Array(readFileSync(entry.path));
  if (bytes.length !== entry.bytes || createHash('sha256').update(bytes).digest('hex') !== entry.sha256)
    throw Error(`Run-time side-module file changed: ${entry.path}`);
  return bytes;
}

/** Install every record; returns how many side modules the image carries.
 * Two packages may load the same library: the same bytes at the same path
 * are installed once, and different bytes at one path are refused. */
export function installRuntimeSideModules(fs: KandeloImageFs, modules: readonly RuntimeSideModule[]): number {
  const installed = new Map<string, string>();
  for (const module of modules) {
    const previous = installed.get(module.guestPath);
    if (previous !== undefined) {
      if (previous !== module.library.sha256) throw Error(`Conflicting run-time side modules at ${module.guestPath}`);
      continue;
    }
    const library = verifiedBytes(module.library);
    const variant = verifiedBytes(module.variant);
    ensureDirRecursive(fs, posix.dirname(module.guestPath));
    fs.writeFile(module.guestPath, library, 0o755);
    const variantPath = sharedMemoryProgramPath(module.library.sha256);
    ensureDirRecursive(fs, posix.dirname(variantPath));
    fs.writeFile(variantPath, variant, 0o755);
    installed.set(module.guestPath, module.library.sha256);
  }
  return installed.size;
}

export function runtimeSideModulesFromEnvironment(env: NodeJS.ProcessEnv): readonly RuntimeSideModule[] {
  const path = env.WASM_POSIX_DEP_RUNTIME_SIDE_MODULES;
  if (path === undefined) return [];
  if (!env.WASM_POSIX_DEP_NAME) throw Error('Run-time side modules require a resolver consumer identity');
  return loadRuntimeSideModules(path, env.WASM_POSIX_DEP_NAME);
}
