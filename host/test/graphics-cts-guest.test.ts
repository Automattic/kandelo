// The conformance runner on the normal grouped path (Rust GPU slice 6
// Task 6, ruling H8, review focus 5). The guest image holds the
// graphics-cts package's ordinary dEQP executable at /bin and the
// package's own grouped output (its `-shared.zip`, which the resolver
// derives with the SDK translator) at the path the shell composer uses,
// addressed by the ordinary executable's digest. The runner launches the
// ordinary path into the display memory group on a kgpu display computer,
// and refuses a run whose process is not a group participant.
import { describe, expect, it, vi } from 'vitest';
import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { join, resolve } from 'node:path';
import { existsSync, readFileSync } from 'node:fs';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../src/shared/binary-resolver';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../../images/vfs/lib/zip';
import { CTS_SUITES } from '../../tests/graphics/cts-plan.mjs';

const root = resolve(import.meta.dirname, '../..');

// The runner must never convert a program itself: running the SDK
// translator (which the harness once did) fails this file.
const translatorRuns = vi.hoisted(() => ({ count: 0 }));
vi.mock('node:child_process', async original => {
  const actual = await original<typeof import('node:child_process')>();
  return {
    ...actual,
    execFileSync: ((file: string, ...rest: unknown[]) => {
      if (String(file).endsWith('wasm32-kandelo-shared-memory')) translatorRuns.count++;
      return (actual.execFileSync as (...args: unknown[]) => unknown)(file, ...rest);
    }) as typeof actual.execFileSync,
  };
});

const { assertCtsGroupParticipant, buildCtsGuest, ctsArguments, ctsCaselistArguments, ctsCaselistExportPath,
  ctsKgpuSurface, CtsInfrastructureError } = await import('../../tests/graphics/cts-guest');

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

/** Whether this checkout has built the package (developer-local, like the
 * dEQP runs; CI does not build it). Its outputs resolve as one closure, so
 * a build without the grouped outputs does not count as built. */
function packageBuilt(): boolean {
  try { return existsSync(resolveBinary(CTS_SUITES.egl.grouped)); } catch { return false; }
}
const BUILD_COMMAND = 'needs xtask bootstrap graphics-cts (developer-local; CI does not build it)';

describe('dEQP from its packaged grouped executables (slice 6 Task 6)', () => {
  it.skipIf(!packageBuilt())(`guest_image_has_packaged_alternative${packageBuilt() ? '' : ` (${BUILD_COMMAND})`}`, async () => {
    for (const suite of ['egl', 'gles2', 'gles3'] as const) {
      const guest = await buildCtsGuest(suite);
      const ordinary = new Uint8Array(readFileSync(resolveBinary(CTS_SUITES[suite].program)));
      const archive = new Uint8Array(readFileSync(resolveBinary(CTS_SUITES[suite].grouped)));
      const entries = parseZipCentralDirectory(archive);
      expect(entries.map(entry => entry.fileName)).toEqual(['program.wasm']);
      const grouped = extractZipEntry(archive, entries[0]!);
      const fs = KandeloImageFs.create();
      try {
        fs.loadImage(guest.image);
        // The ordinary executable at its guest path, byte for byte.
        expect(sha256(fs.readFile(guest.guestPath))).toBe(sha256(ordinary));
        // The package's grouped output where the shell composer installs
        // it, addressed by the ordinary executable's digest.
        expect(sha256(fs.readFile(sharedMemoryProgramPath(sha256(ordinary))))).toBe(sha256(grouped));
      } finally { fs.reset(); }
      expect(guest.artifacts.program).toBe(sha256(ordinary));
      expect(guest.artifacts.groupedProgram).toBe(sha256(grouped));
      expect(guest.artifacts.groupedArchive).toBe(sha256(archive));
    }
    expect(translatorRuns.count, 'the runner converted a program itself').toBe(0);
  }, 300_000);

  it('run_refuses_ungrouped_launch', () => {
    const usage = (processes: number) => ({ admission: { processes } });
    // A run whose computer has no memory group, or whose launched process
    // is not a participant, is an infrastructure error: no case verdict
    // may come from an ordinary process.
    expect(() => assertCtsGroupParticipant(null)).toThrow(CtsInfrastructureError);
    expect(() => assertCtsGroupParticipant(usage(0))).toThrow(/not a memory-group participant/);
    expect(() => assertCtsGroupParticipant(usage(1))).not.toThrow();
  });

  it('gles2_on_display_computer', () => {
    // GLES2 renders into hidden GBM windows of the driver's RGBA8888,
    // depth 24, stencil 8 GBM config, at the slice 5 pbuffers' 512x512.
    const window = ctsArguments('gles2', 'window');
    expect(window).toEqual(expect.arrayContaining(['--deqp-egl-display-type=gbm', '--deqp-egl-window-type=gbm',
      '--deqp-surface-type=window', '--deqp-visibility=hidden', '--deqp-gl-config-name=rgba8888d24s8ms0',
      '--deqp-surface-width=512', '--deqp-surface-height=512']));
    expect(window).not.toContain('--deqp-surface-type=pbuffer');
    // KANDELO_CTS_KGPU_SURFACE=pbuffer keeps the slice 5 arguments, for
    // comparison runs (Open decision 4).
    expect(ctsArguments('gles2', 'pbuffer')).toEqual(['deqp-gles2', '--deqp-caselist-file=/tmp/caselist.txt',
      '--deqp-archive-dir=/cts', '--deqp-log-filename=/tmp/result.qpa', '--deqp-surface-type=pbuffer',
      '--deqp-gl-config-name=rgba8888d24s8ms0']);
    expect(ctsKgpuSurface({})).toBe('window');
    expect(ctsKgpuSurface({ KANDELO_CTS_KGPU_SURFACE: 'pbuffer' })).toBe('pbuffer');
    expect(() => ctsKgpuSurface({ KANDELO_CTS_KGPU_SURFACE: 'pixmap' })).toThrow(/KANDELO_CTS_KGPU_SURFACE/);
    // Set but empty is refused here and by run-graphics-cts.sh alike
    // (Tasks 6-7 review m5).
    expect(() => ctsKgpuSurface({ KANDELO_CTS_KGPU_SURFACE: '' })).toThrow(/KANDELO_CTS_KGPU_SURFACE/);
    const script = (surface: string) => spawnSync('bash',
      [join(root, 'scripts/run-graphics-cts.sh'), 'gles2', 'firefox', 'info'],
      { env: { ...process.env, KANDELO_CTS_KGPU_SURFACE: surface }, encoding: 'utf8' });
    for (const surface of ['', 'pixmap']) {
      const run = script(surface);
      expect(run.status, `${JSON.stringify(surface)}: ${run.stderr}`).toBe(2);
      expect(run.stderr).toMatch(/KANDELO_CTS_KGPU_SURFACE/);
    }
    // The retired stack switch is a usage error, as is Node, which has no
    // WebGL 2 renderer for the driver.
    for (const argv of [['gles2', 'firefox', 'info', '--stack', 'kgpu'], ['egl', 'node']]) {
      const run = spawnSync('bash', [join(root, 'scripts/run-graphics-cts.sh'), ...argv], { encoding: 'utf8' });
      expect(run.status, `${argv.join(' ')}: ${run.stderr}`).toBe(2);
      expect(run.stderr).toMatch(/usage:/);
    }
    // EGL takes no surface switch.
    expect(ctsArguments('egl', 'pbuffer')).toEqual(ctsArguments('egl', 'window'));
    // GLES3 renders as GLES2 does, under its own name.
    for (const surface of ['window', 'pbuffer'] as const) {
      expect(ctsArguments('gles3', surface)).toEqual(['deqp-gles3', ...ctsArguments('gles2', surface).slice(1)]);
    }
    // --caselist takes no --strict.
    for (const argv of [['gles3', 'chromium', '--caselist', '--strict']]) {
      const run = spawnSync('bash', [join(root, 'scripts/run-graphics-cts.sh'), ...argv], { encoding: 'utf8' });
      expect(run.status, `${argv.join(' ')}: ${run.stderr}`).toBe(2);
      expect(run.stderr).toMatch(/usage:/);
    }
  });

  it('caselist_run_enumerates_on_the_run_computer', () => {
    // The case-list run creates the package's render context on the
    // computer and config a run uses, and writes upstream's default name
    // under /tmp.
    const args = ctsCaselistArguments('gles3', 'window');
    expect(args[0]).toBe('deqp-gles3');
    expect(args).toEqual(expect.arrayContaining(['--deqp-runmode=txt-caselist', '--deqp-archive-dir=/cts',
      '--deqp-caselist-export-file=/tmp/${packageName}-cases.${typeExtension}',
      ...ctsArguments('gles3', 'window').filter(arg => !/caselist-file|log-filename|archive-dir/.test(arg))]));
    expect(args.some(arg => arg.startsWith('--deqp-caselist-file='))).toBe(false);
    expect(ctsCaselistExportPath('gles3')).toBe('/tmp/dEQP-GLES3-cases.txt');
  });
});
