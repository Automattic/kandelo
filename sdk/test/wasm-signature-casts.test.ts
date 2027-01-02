import { execFile } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { afterAll, beforeAll, expect, it } from 'vitest';

// The SDK compiler plugin's function-pointer cast warning
// (docs/sdk-guide.md, "Function-pointer casts that trap").

const TRAPS = `
typedef void (*sig_fn)(int);
typedef unsigned (*timer_cb)(unsigned, void *);
typedef long long (*wide_fn)(long long);
void no_args(void) {}
unsigned one_arg(unsigned i) { return i; }
sig_fn named = (sig_fn)no_args;
timer_cb missing = (timer_cb)one_arg;
sig_fn via_void = (sig_fn)(void *)no_args;
int (*typed)(int);
wide_fn converted(void) { return (wide_fn)typed; }
int add_timer(unsigned ms, timer_cb cb, void *param);
static int set_timeout(int ms, void (*callback)(void)) {
  return add_timer(ms, (timer_cb)callback, 0);
}
int arm(void) { return set_timeout(1, no_args); }
`;

const KEEPS = `
struct x509;
struct big { int a, b, c; };
typedef void (*generic_fn)(void);
typedef void (*free_fn)(void *);
typedef long (*long_fn)(long);
typedef void (*big_fn)(struct big *);
struct dispatch { int id; generic_fn function; };
void x509_free(struct x509 *p) { (void)p; }
int as_int(int i) { return i; }
void by_value(struct big b) { (void)b; }
free_fn pointer_params = (free_fn)x509_free;
long_fn same_width = (long_fn)as_int;
big_fn aggregate = (big_fn)by_value;
generic_fn stored = (generic_fn)as_int;
free_fn cast_back(const struct dispatch *d) { return (free_fn)d->function; }
int call(int kind, generic_fn fn, int a, int b) {
  if (kind == 1) return ((int (*)(int))fn)(a);
  return ((int (*)(int, int))fn)(a, b);
}
int run(void) { return call(1, (generic_fn)as_int, 1, 2); }
`;

let root: string;
beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), 'kandelo-wasm-casts-'));
});
afterAll(() => {
  rmSync(root, { recursive: true, force: true });
});

async function warnings(name: string, source: string, flags: string[] = []): Promise<string[]> {
  const file = join(root, `${name}.c`);
  writeFileSync(file, source);
  const { stderr } = await promisify(execFile)(
    'wasm32-kandelo-cc', [...flags, '-c', file, '-o', join(root, `${name}.o`)],
  );
  return stderr.split('\n').filter(line => line.includes('warning: '));
}

it('warns about each cast after which a call traps', async () => {
  const found = await warnings('traps', TRAPS);
  const lines = found.map(line => Number(line.match(/traps\.c:(\d+):/)?.[1]));
  expect(lines).toEqual([7, 8, 9, 11, 16]);
  expect(found.every(line => line.endsWith('[-Wcast-function-type-mismatch]'))).toBe(true);
  expect(found[0]).toContain(
    "'no_args' has signature () -> (), but the call uses (i32) -> ()",
  );
}, 120_000);

it('stays quiet about casts that keep the Wasm signature or store a function generically', async () => {
  expect(await warnings('keeps', KEEPS)).toEqual([]);
}, 120_000);

it('warns when a variadic function is called without a prototype', async () => {
  const found = await warnings('variadic', `
int printf(const char *, ...);
int plain(int);
typedef int Function();
Function *variadic = (Function *)printf;
Function *fixed = (Function *)plain;
`, ['-std=gnu17']);
  expect(found.map(line => Number(line.match(/variadic\.c:(\d+):/)?.[1]))).toEqual([5]);
  expect(found[0]).toContain("calling variadic function 'printf'");
}, 120_000);

it('is controlled by -Wcast-function-type-mismatch and stays a warning under -Werror', async () => {
  expect(await warnings('quiet', TRAPS, ['-Wno-cast-function-type-mismatch'])).toEqual([]);
  expect(await warnings('werror', TRAPS, ['-Werror'])).toHaveLength(5);
}, 120_000);

it("leaves Clang's -Wcast-function-type-strict to projects that ask for it", async () => {
  const strict = (found: string[]) =>
    found.filter(line => line.endsWith('[-Wcast-function-type-strict]'));
  expect(strict(await warnings('default', KEEPS))).toEqual([]);
  // Each cast in KEEPS converts between incompatible C function types.
  const found = strict(await warnings('strict', KEEPS, ['-Wcast-function-type-strict']));
  expect(found.map(line => Number(line.match(/strict\.c:(\d+):/)?.[1])))
    .toEqual([12, 13, 14, 15, 16, 18, 19, 21]);
}, 120_000);
