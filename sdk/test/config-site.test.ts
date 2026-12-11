import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { describe, it, expect } from 'vitest';

const CONFIG_SITE = fileURLToPath(new URL('../config.site', import.meta.url));

function dynamicLoadingSiteFacts(overrides: Record<string, string> = {}): string[] {
  const printFacts = [
    '. "$1";',
    'printf "%s\\n"',
    '"${ac_cv_func_dlopen-unset}"',
    '"${ac_cv_lib_dl_dlopen-unset}"',
    '"${ac_cv_search_dlclose-unset}"',
    '"${ac_cv_search_dlerror-unset}"',
    '"${ac_cv_search_dlopen-unset}"',
    '"${ac_cv_search_dlsym-unset}"',
  ].join(' ');
  const output = execFileSync(
    'bash',
    ['-c', printFacts, 'bash', CONFIG_SITE],
    { encoding: 'utf8', env: { ...process.env, ...overrides } },
  );
  return output.trimEnd().split('\n');
}

// Functions and headers musl and the SDK lack are configure's to find: a
// package's dependencies can supply them (ncurses' termcap.h and tgetent for
// bash, zlib's zlib.h), and a preset "no" would hide them. config.site says
// "no" only for what Kandelo refuses (`refused` in sdk/autoconf-probes.toml).
const leftToConfigure = [
  'ac_cv_func_arc4random',
  'ac_cv_func_close_range',
  'ac_cv_func_fmtcheck',
  'ac_cv_func_getprogname',
  'ac_cv_func_mbschr',
  'ac_cv_header_error_h',
  'ac_cv_header_sys_event_h',
  'ac_cv_header_termcap_h',
  'ac_cv_header_zlib_h',
] as const;

function leftToConfigureSiteFacts(overrides: Record<string, string> = {}): string[] {
  const printFacts = [
    '. "$1";',
    'printf "%s\\n"',
    ...leftToConfigure.map((name) => '"${' + name + '-unset}"'),
  ].join(' ');
  const env: Record<string, string | undefined> = { ...process.env, ...overrides };
  for (const name of leftToConfigure) if (!(name in overrides)) delete env[name];
  const output = execFileSync('bash', ['-c', printFacts, 'bash', CONFIG_SITE], { encoding: 'utf8', env });
  return output.trimEnd().split('\n');
}

const gnulibBehaviorFacts = [
  'gl_cv_func_strcasecmp_works',
  'gl_cv_func_strerror_0_works',
] as const;

function gnulibSiteFacts(overrides: Record<string, string> = {}): string[] {
  const printFacts = [
    '. "$1";',
    'printf "%s\\n"',
    ...gnulibBehaviorFacts.map((name) => `"$${name}"`),
  ].join(' ');
  const output = execFileSync(
    'bash',
    ['-c', printFacts, 'bash', CONFIG_SITE],
    { encoding: 'utf8', env: { ...process.env, ...overrides } },
  );
  return output.trimEnd().split('\n');
}

// musl's <stdio_ext.h> internals (src/stdio/ext.c, ext2.c). gnulib's
// freading/fseterr/fpurge/... modules poke the FILE struct directly unless the
// matching HAVE___* is defined, and that fallback has no musl branch (it emits
// `#error "Please port gnulib ..."`). Every symbol here is a defined ' T '
// symbol in sysroot/lib/libc.a, so config.site must report it present
// authoritatively rather than leaving it to a link probe that only passes by
// accident of -Wl,--allow-undefined.
const presentStdioExtFacts = [
  'ac_cv_func___fbufsize',
  'ac_cv_func___flbf',
  'ac_cv_func___fpending',
  'ac_cv_func___fpurge',
  'ac_cv_func___freadable',
  'ac_cv_func___freadahead',
  'ac_cv_func___freading',
  'ac_cv_func___freadptr',
  'ac_cv_func___freadptrinc',
  'ac_cv_func___fseterr',
  'ac_cv_func___fsetlocking',
  'ac_cv_func___fwritable',
  'ac_cv_func___fwriting',
] as const;

function presentStdioExtSiteFacts(overrides: Record<string, string> = {}): string[] {
  const printFacts = [
    '. "$1";',
    'printf "%s\\n"',
    ...presentStdioExtFacts.map((name) => `"$${name}"`),
  ].join(' ');
  const output = execFileSync(
    'bash',
    ['-c', printFacts, 'bash', CONFIG_SITE],
    { encoding: 'utf8', env: { ...process.env, ...overrides } },
  );
  return output.trimEnd().split('\n');
}

describe('config.site dynamic loading facts', () => {
  // The SDK links its dlopen loader into any program that calls the dlfcn
  // functions, so configure probes them for real instead of reading presets.
  it('leaves the dlfcn probes to configure', () => {
    expect(dynamicLoadingSiteFacts()).toEqual(Array(6).fill('unset'));
  });

  it('preserves caller overrides', () => {
    expect(dynamicLoadingSiteFacts({
      ac_cv_search_dlopen: 'custom-dlopen-provider',
    })).toEqual(['unset', 'unset', 'unset', 'unset', 'custom-dlopen-provider', 'unset']);
  });
});

describe('config.site absent headers and functions', () => {
  it('leaves absences Kandelo does not refuse to configure', () => {
    expect(leftToConfigureSiteFacts()).toEqual(leftToConfigure.map(() => 'unset'));
  });

  it('preserves caller answers', () => {
    const facts = leftToConfigureSiteFacts({ ac_cv_func_mbschr: 'no' });
    expect(facts[leftToConfigure.indexOf('ac_cv_func_mbschr')]).toBe('no');
  });
});

describe('config.site musl stdio_ext facts', () => {
  it('reports musl stdio_ext internals present so gnulib skips the FILE-poking fallback', () => {
    expect(presentStdioExtSiteFacts()).toEqual(presentStdioExtFacts.map(() => 'yes'));
  });

  it('preserves caller overrides for stdio_ext internals', () => {
    const facts = presentStdioExtSiteFacts({ ac_cv_func___freading: 'no' });
    expect(facts[presentStdioExtFacts.indexOf('ac_cv_func___freading')]).toBe('no');
  });
});

describe('config.site gnulib behavior facts', () => {
  it('reports working target string behavior', () => {
    expect(gnulibSiteFacts()).toEqual(gnulibBehaviorFacts.map(() => 'yes'));
  });

  it('preserves caller overrides for target string behavior', () => {
    expect(gnulibSiteFacts({
      gl_cv_func_strcasecmp_works: 'no',
      gl_cv_func_strerror_0_works: 'no',
    })).toEqual(['no', 'no']);
  });
});

function hostOperatingSystemSiteFact(overrides: Record<string, string> = {}): string {
  const output = execFileSync(
    'bash',
    ['-c', '. "$1"; printf "%s\\n" "$gl_cv_host_operating_system"', 'bash', CONFIG_SITE],
    { encoding: 'utf8', env: { ...process.env, ...overrides } },
  );
  return output.trimEnd();
}

describe('config.site operating-system identity', () => {
  it('names Kandelo as the operating system for gnulib host-os', () => {
    expect(hostOperatingSystemSiteFact()).toBe('Kandelo');
  });

  it('preserves a caller-provided operating-system name', () => {
    expect(hostOperatingSystemSiteFact({ gl_cv_host_operating_system: 'Other' })).toBe('Other');
  });
});

function siteFacts(names: readonly string[], overrides: Record<string, string> = {}): string[] {
  const printFacts = ['. "$1";', 'printf "%s\\n"', ...names.map((name) => `"$${name}"`)].join(' ');
  const env: Record<string, string | undefined> = { ...process.env, ...overrides };
  if (!('WASM_POSIX_TARGET_ARCH' in overrides)) delete env.WASM_POSIX_TARGET_ARCH;
  for (const name of names) if (!(name in overrides)) delete env[name];
  const output = execFileSync('bash', ['-c', printFacts, 'bash', CONFIG_SITE], {
    encoding: 'utf8',
    env,
  });
  return output.trimEnd().split('\n');
}

describe('config.site answers that agree with the sysroot and kernel', () => {
  // musl's clock_t is long.
  it('sizes clock_t for each target', () => {
    expect(siteFacts(['ac_cv_sizeof_clock_t'])).toEqual(['4']);
    expect(siteFacts(['ac_cv_sizeof_clock_t'], { WASM_POSIX_TARGET_ARCH: 'wasm32' })).toEqual(['4']);
    expect(siteFacts(['ac_cv_sizeof_clock_t'], { WASM_POSIX_TARGET_ARCH: 'wasm64' })).toEqual(['8']);
  });

  it('reports functions present that link and work', () => {
    expect(siteFacts(['ac_cv_func_clock_nanosleep', 'ac_cv_func_pthread_create'])).toEqual(['yes', 'yes']);
  });

  // Kandelo refuses these (`refused` in sdk/autoconf-probes.toml): mprotect
  // is opt-in through -lkandelo-mprotect, because Wasm cannot enforce page
  // protection; process_vm_readv links but the kernel returns ENOSYS; Wasm
  // cannot switch stacks for the ucontext functions; and the sysroot leaves
  // out the STREAMS headers.
  it('keeps what Kandelo refuses absent', () => {
    const refused = [
      'ac_cv_func_getcontext',
      'ac_cv_func_mprotect',
      'ac_cv_func_process_vm_readv',
      'ac_cv_func_setcontext',
      'ac_cv_header_stropts_h',
      'ac_cv_header_sys_stropts_h',
    ];
    expect(siteFacts(refused)).toEqual(refused.map(() => 'no'));
  });

  it('preserves caller overrides', () => {
    expect(siteFacts(['ac_cv_sizeof_clock_t', 'ac_cv_func_pthread_create'], {
      ac_cv_sizeof_clock_t: '16',
      ac_cv_func_pthread_create: 'no',
    })).toEqual(['16', 'no']);
  });
});
