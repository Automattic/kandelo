import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { compileSdkFixture } from './compile-sdk-fixture';
import { GROUP_HOLDER_PATH } from './fixture-memory-group';

/** Put the program that `fixtureMemoryGroup` starts into an image. */
export function writeGroupHolder(image: { writeFile(path: string, bytes: Uint8Array, mode: number): void }): void {
  const fixture = compileSdkFixture(new URL('../fixtures/group-holder.c', import.meta.url), [], { forkInstrument: true });
  try {
    const grouped = `${fixture.programPath}.grouped.wasm`;
    execFileSync(fileURLToPath(new URL('../../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', grouped], { stdio: 'pipe' });
    image.writeFile(GROUP_HOLDER_PATH, new Uint8Array(readFileSync(grouped)), 0o755);
  } finally { fixture.cleanup(); }
}
