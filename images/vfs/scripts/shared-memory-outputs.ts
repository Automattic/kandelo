/** Install ordinary producer-owned shared-memory outputs through normal lazy archives. */
import { realpathSync } from 'node:fs';
import { isAbsolute, resolve } from 'node:path';
import { readBuildInputs } from './read-build-inputs';
import { loadLazyArchive, registerManifestLazyArchive } from '../../../tools/mkrootfs/src/lazy-archive.ts';
import type { ManifestArchive } from '../../../tools/mkrootfs/src/manifest.ts';
import { sharedMemoryProgramPath } from '../../../host/src/shared-memory-program';
import type { KandeloImageFs } from '../lib/kandelo-image-fs';

export interface SharedMemoryOutput {
  packageName: string;
  sourceSha256: string;
  archive: { path: string; resolverPath: string; bytes: number; sha256: string };
}
const sha = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
function fields(value: unknown, names: string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).sort().join(',') !== names.sort().join(','))
    throw Error('Invalid shared-memory output metadata fields');
}
export function loadSharedMemoryOutputs(path: string, consumerPackage: string): readonly SharedMemoryOutput[] {
  const metadata = readBuildInputs(path);
  fields(metadata, ['schema', 'kind', 'consumerPackage', 'outputs']);
  if (metadata.schema !== 1 || metadata.kind !== 'kandelo-dependency-shared-memory-outputs'
      || metadata.consumerPackage !== consumerPackage || !Array.isArray(metadata.outputs) || metadata.outputs.length > 4096)
    throw Error('Invalid shared-memory dependency outputs');
  for (const output of metadata.outputs) {
    fields(output, ['packageName', 'sourceSha256', 'archive']);
    fields(output.archive, ['path', 'resolverPath', 'bytes', 'sha256']);
    const archive = output.archive;
    if (typeof output.packageName !== 'string' || !/^[a-z0-9][a-z0-9._-]*$/.test(output.packageName) || !sha(output.sourceSha256)
        || typeof archive.path !== 'string' || !isAbsolute(archive.path) || resolve(archive.path) !== archive.path
        || realpathSync(archive.path) !== archive.path || !sha(archive.sha256)
        || typeof archive.resolverPath !== 'string' || !archive.resolverPath.startsWith('programs/wasm32/')
        || archive.resolverPath.includes('\\') || archive.resolverPath.split('/').some(part => !part || part === '.' || part === '..')
        || /[\u0000-\u001f\u007f]/.test(archive.resolverPath)
        || !Number.isSafeInteger(archive.bytes) || Number(archive.bytes) < 1 || Number(archive.bytes) > 512*1024*1024)
      throw Error('Invalid shared-memory dependency output');
  }
  return metadata.outputs as unknown as SharedMemoryOutput[];
}
export function installSharedMemoryOutputs(fs: KandeloImageFs, outputs: readonly SharedMemoryOutput[]): number {
  const installed = new Map<string, string>();
  for (const output of outputs) {
    const { archive, sourceSha256 } = output;
    const previous = installed.get(sourceSha256);
    if (previous !== undefined) {
      if (previous !== archive.sha256) throw Error('Conflicting shared-memory variants for one executable');
      continue;
    }
    const path = sharedMemoryProgramPath(sourceSha256);
    const declaration: ManifestArchive = {
      kind: "lazy-archive",
      url: `kandelo-lazy:${archive.resolverPath}`,
      base: path.slice(0, -"/program.wasm".length),
      package: output.packageName,
      fmodePolicy: "fixed",
      uid: 0,
      gid: 0,
      lineNumber: 0,
    };
    const loaded = loadLazyArchive(declaration, archive.path);
    if (loaded.integrity.bytes !== archive.bytes || loaded.integrity.sha256 !== archive.sha256)
      throw Error('Shared-memory package output changed');
    const [only] = loaded.zipEntries;
    if (loaded.zipEntries.length !== 1 || only.fileName !== 'program.wasm' || only.isDirectory || only.isSymlink)
      throw Error('Invalid shared-memory package archive');
    registerManifestLazyArchive(fs, loaded);
    fs.chmod(path, 0o755);
    installed.set(sourceSha256, archive.sha256);
  }
  return installed.size;
}
export function sharedMemoryOutputsFromEnvironment(env: NodeJS.ProcessEnv): readonly SharedMemoryOutput[] {
  const path = env.WASM_POSIX_DEP_SHARED_MEMORY_OUTPUTS;
  if (path === undefined) return [];
  if (!env.WASM_POSIX_DEP_NAME) throw Error('Shared-memory outputs require a resolver consumer identity');
  return loadSharedMemoryOutputs(path, env.WASM_POSIX_DEP_NAME);
}
