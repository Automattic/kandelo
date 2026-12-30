import { expect, it } from 'vitest';
import { createHash } from 'node:crypto';
import { sharedMemoryProgramPath, memoryGroupSourceDigest, MemoryGroupSourceDigests } from '../src/program/shared-memory-program';
it('addresses derived programs by exact ordinary executable content', async () => {
  const bytes = new TextEncoder().encode('ordinary executable');
  const digest = await memoryGroupSourceDigest(bytes.buffer);
  expect(digest).toBe(createHash('sha256').update(bytes).digest('hex'));
  expect(sharedMemoryProgramPath(digest)).toBe(`/usr/libexec/kandelo/memory-group/${digest}/program.wasm`);
  expect(await memoryGroupSourceDigest(new TextEncoder().encode('changed executable').buffer)).not.toBe(digest);
});
it.each(['', '../foo', '/tmp/file', 'A'.repeat(64), 'a'.repeat(63), 'a'.repeat(65), 'a'.repeat(63) + '/'])('rejects a malformed source identity %j', value => {
  expect(() => sharedMemoryProgramPath(value)).toThrow('digest');
});

it('reuses a digest only for the same kernel-attested identity', async () => {
  const digests = new MemoryGroupSourceDigests();
  const first = new TextEncoder().encode('first executable').buffer;
  const second = new TextEncoder().encode('second executable').buffer;
  const sha = (bytes: ArrayBuffer) => createHash('sha256').update(new Uint8Array(bytes)).digest('hex');
  const kernel = {} as WebAssembly.Instance;
  const other = {} as WebAssembly.Instance;
  expect(await digests.digest(first, { kernel, version: 7n })).toBe(sha(first));
  // The same version means the same bytes, so the remembered digest is used.
  expect(await digests.digest(second, { kernel, version: 7n })).toBe(sha(first));
  // Another kernel numbers its versions independently.
  expect(await digests.digest(second, { kernel: other, version: 7n })).toBe(sha(second));
  expect(await digests.digest(second, { kernel, version: 8n })).toBe(sha(second));
  const archiveKey = new Uint8Array(32).fill(3);
  expect(await digests.digest(first, { archiveKey })).toBe(sha(first));
  expect(await digests.digest(second, { archiveKey: archiveKey.slice() })).toBe(sha(first));
  // Without an identity the bytes are always hashed.
  expect(await digests.digest(second)).toBe(sha(second));
  expect(await digests.digest(first)).toBe(sha(first));
});
