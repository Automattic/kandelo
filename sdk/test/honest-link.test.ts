import { describe, expect, it } from 'vitest';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// Executables may leave undefined only the imports the host supplies
// (libc/glue/kandelo-link-imports.txt, generated from base and versioned
// extension declarations). Anything else must fail the link, so
// configure checks tell the truth and programs cannot ship calls to
// functions Kandelo lacks.
const repo = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const cc = join(repo, 'sdk/bin/wasm32posix-cc');

function link(source: string, extra: string[] = []) {
  const dir = mkdtempSync(join(tmpdir(), 'honest-link-'));
  const src = join(dir, 't.c');
  const artifact = join(dir, 't.wasm');
  writeFileSync(src, source);
  return { ...spawnSync(cc, [src, '-o', artifact, ...extra], { encoding: 'utf8' }), artifact };
}

describe('honest executable links', () => {
  it('fails to link a call to a function no library defines', () => {
    const r = link('int no_such_function(void);\nint main(void){return no_such_function();}\n');
    expect(r.status).not.toBe(0);
    expect(r.stderr).toMatch(/undefined symbol: no_such_function/);
  });

  it('still links an ordinary program', () => {
    const r = link('#include <stdio.h>\nint main(void){puts("ok");return 0;}\n');
    expect(r.status, r.stderr).toBe(0);
  });

  it('applies the executable link contract inside nested compiler response files', () => {
    const dir = mkdtempSync(join(tmpdir(), 'honest link response '));
    const src = join(dir, 't.c'), out = join(dir, 't.wasm');
    writeFileSync(src, '#include <stdio.h>\nint main(void){puts("response");return 0;}\n');
    const quote = (value: string) => '"' + value.replaceAll('\\', '\\\\').replaceAll('"', '\\"') + '"';
    const inner = join(dir, 'inner.rsp'), outer = join(dir, 'outer.rsp');
    // Exceeds the SDK's argv transport threshold, as a real Meson link does.
    const padding = Array.from({ length: 1000 }, (_, i) => `-DSDK_RESPONSE_PADDING_${i}=1`);
    writeFileSync(inner, [...padding, src, '-Wl,--start-group', '-lc', '-Wl,--end-group', '-o', out].map(quote).join('\n'));
    writeFileSync(outer, quote('@' + inner));
    const result = spawnSync(cc, ['@' + outer], { encoding: 'utf8' });
    expect(result.status, result.stderr).toBe(0);
    const missing = join(dir, 'missing.c');
    writeFileSync(missing, 'int response_undefined(void); int main(void){return response_undefined();}\n');
    writeFileSync(inner, [missing, '-Wl,--start-group', '-lc', '-Wl,--end-group', '-o', out].map(quote).join('\n'));
    const rejected = spawnSync(cc, ['@' + outer], { encoding: 'utf8' });
    expect(rejected.status).not.toBe(0);
    expect(rejected.stderr).toContain('undefined symbol: response_undefined');
  });

  it('preserves empty quoted response arguments like direct compiler arguments', () => {
    const dir = mkdtempSync(join(tmpdir(), 'honest empty response '));
    const src = join(dir, 't.c'), direct = join(dir, 'direct.wasm'), out = join(dir, 'response.wasm');
    writeFileSync(src, 'int main(void){return 0;}\n');
    const argumentsFor = (output: string) => ['-I', '', src, '-o', output];
    const ordinary = spawnSync(cc, argumentsFor(direct), { encoding: 'utf8' });
    expect(ordinary.status, ordinary.stderr).toBe(0);
    const quote = (value: string) => '"' + value.replaceAll('\\', '\\\\').replaceAll('"', '\\"') + '"';
    const inner = join(dir, 'inner.rsp'), outer = join(dir, 'outer.rsp');
    writeFileSync(inner, argumentsFor(out).map(quote).join('\n'));
    writeFileSync(outer, quote('@' + inner));
    const response = spawnSync(cc, ['@' + outer], { encoding: 'utf8' });
    expect(response.status, response.stderr).toBe(ordinary.status);
  });

  it('requires the versioned namespace for stack capture', () => {
    const r = link('int __kandelo_stack_capture_v1(void *, unsigned, unsigned);\nint main(void){char b[48];return __kandelo_stack_capture_v1(b,48,1);}\n');
    expect(r.status).not.toBe(0);
    expect(r.stderr).toContain('unsupported required program extension env.__kandelo_stack_capture_v1');
  });

  it('links a typed explicit stack interface and rejects a wrong signature', () => {
    const declaration = '__attribute__((import_module("kandelo.stack.v1"),import_name("__kandelo_stack_capture_v1")))';
    const good = link(`${declaration} int __kandelo_stack_capture_v1(void *, unsigned, unsigned);\nint main(void){char b[48];return __kandelo_stack_capture_v1(b,48,1);}\n`);
    expect(good.status, good.stderr).toBe(0);
    const bad = link(`${declaration} int __kandelo_stack_capture_v1(unsigned);\nint main(void){return __kandelo_stack_capture_v1(0);}\n`);
    expect(bad.status).not.toBe(0);
    expect(bad.stderr).toContain('incompatible function signature');
  });

  it('uses link-time opt-in for psync initializers', () => {
    const operations = link('#include <semaphore.h>\nint main(void){sem_t s = {0};return sem_post(&s);}\n');
    const initializer = link('#include <semaphore.h>\nint main(void){sem_t s;return sem_init(&s,0,1);}\n');
    for (const result of [operations, initializer]) expect(result.status, result.stderr).toBe(0);
    const importsPsync = (artifact: string) => WebAssembly.Module.imports(
      new WebAssembly.Module(readFileSync(artifact)),
    ).some(({ module, name }) => module === 'kandelo.psync.v1' && name === '__kandelo_psync_v1');
    expect(importsPsync(operations.artifact)).toBe(false);
    expect(importsPsync(initializer.artifact)).toBe(true);
  });

  it('links the psync import only when pthread code opts in', () => {
    const programs = [
      [false, 'pthread_mutex_t m; return pthread_mutex_init(&m, 0) || pthread_mutex_lock(&m);'],
      [true, 'pthread_mutexattr_t a; return pthread_mutexattr_init(&a) || pthread_mutexattr_setpshared(&a, PTHREAD_PROCESS_PRIVATE);'],
      [true, 'pthread_spinlock_t s; return pthread_spin_init(&s, PTHREAD_PROCESS_PRIVATE);'],
    ] as const;
    for (const [importsPsync, program] of programs) {
      const result = link(`#include <pthread.h>\nint main(void) { ${program} }\n`);
      expect(result.status, result.stderr).toBe(0);
      const imports = WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(result.artifact)));
      expect(imports.some(imp => imp.module === 'kandelo.psync.v1')).toBe(importsPsync);
    }
  });

  it('rejects a plain env import of the psync negotiation function', () => {
    const r = link('int __kandelo_psync_v1(void *, unsigned, unsigned);\nint main(void){return __kandelo_psync_v1(0,0,0);}\n');
    expect(r.status).not.toBe(0);
    expect(r.stderr).toContain('unsupported required program extension env.__kandelo_psync_v1');
  });

  it('configure-style check reports a missing function as absent', () => {
    // autoconf AC_CHECK_FUNCS shape: an unprototyped declaration and a call.
    const r = link('char closesocket();\nint main(void){return closesocket();}\n');
    expect(r.status).not.toBe(0);
  });

  it('never passes --allow-undefined to wasm-ld for an executable', () => {
    const r = link('int main(void){return 0;}\n', ['-###']);
    expect(r.stderr).not.toMatch(/--allow-undefined(?!-file)/);
    expect(r.stderr).toMatch(/--allow-undefined-file=\S*kandelo-link-imports\.txt/);
  });
});
