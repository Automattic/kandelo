// A constant of <kandelo/kgpu_stream.h>, the header `cargo xtask dump-abi`
// derives from crates/kgpu-stream, so tests that hand-make streams cannot
// go stale when the crate's version or limits change (Task 4 review m8).
// One parser for every such test (Task 5 review m7).
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const HEADER = join(resolve(import.meta.dirname, '../../..'), 'crates/kgpu-stream/include/kandelo/kgpu_stream.h');
let text: string | null = null;

/** The value of `#define NAME (0x…u)` in kgpu_stream.h; throws if absent. */
export function kgpuStreamConstant(name: string): number {
  text ??= readFileSync(HEADER, 'utf8');
  const found = new RegExp(`#define ${name} \\((0x[0-9a-f]+)u\\)`).exec(text);
  if (!found) throw new Error(`kgpu_stream.h names no ${name}`);
  return Number(found[1]);
}
