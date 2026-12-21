// Kandelo copy of Node.js v26.13.0 test/es-module/test-esm-tla-syntax-errors-not-recognized-as-tla-error.mjs:
// https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-esm-tla-syntax-errors-not-recognized-as-tla-error.mjs
// kandelo-upstream: test/es-module/test-esm-tla-syntax-errors-not-recognized-as-tla-error.mjs b29c29757192a1d37ee85eb766e2a72f837f17155e1ba17b7da3604cea1f4c00
// The upstream test matches V8's wording of engine errors. Kandelo's Node
// runs on SpiderMonkey, which raises the same errors in its own words.
// The only change is that each such pattern also accepts SpiderMonkey's
// wording; every other assertion is unchanged.
// [KANDELO-MUST-REPLACE] Tolerated, not accepted: the maintainer chose
// this copy on 2026-12-21 (Node survey, Loading family) until the Node
// bridge reports these engine errors in V8's words. That bridge change
// replaces it; then the original must pass and this copy goes. The survey
// verifies the upstream hash above when it stages this copy; update the
// copy when Node's test changes.

import { spawnPromisified } from '../common/index.mjs';
import { describe, it } from 'node:test';
import assert from 'node:assert';

describe('unusual top-level await syntax errors', () => {
  const expressions = [
    // string
    { expression: '""' },
    // number
    { expression: '0' },
    // boolean
    { expression: 'true' },
    // null
    { expression: 'null' },
    // undefined
    { expression: 'undefined' },
    // object
    { expression: '{}' },
    // array
    { expression: '[]' },
    // new
    { expression: 'new Date()' },
    // identifier
    { initialize: 'const a = 2;', expression: 'a' },
  ];
  it('should not crash the process', async () => {
    for (const { expression, initialize } of expressions) {
      const wrapperExpressions = [
        `function callAwait() {}; callAwait(await ${expression});`,
        `if (await ${expression}) {}`,
        `{ key: await ${expression} }`,
        `[await ${expression}]`,
        `(await ${expression})`,
      ];
      for (const wrapperExpression of wrapperExpressions) {
        const { code, signal, stdout, stderr } = await spawnPromisified(process.execPath, [
          '--eval',
          `
          ${initialize || ''}
          ${wrapperExpression}
          `,
        ]);

        assert.strictEqual(stderr, '');
        assert.strictEqual(stdout, '');
        assert.strictEqual(code, 0);
        assert.strictEqual(signal, null);
      }
    }
  });

  it('should throw the error for unrelated syntax errors', async () => {
    const expression = 'foo bar';
    const wrapperExpressions = [
      [`function callSyntaxError() {}; callSyntaxError(${expression});`, /missing \) after argument list/],
      [`if (${expression}) {}`, /Unexpected identifier|missing \) after condition/],
      [`{ key: ${expression} }`, /Unexpected identifier|unexpected token: identifier/],
      [`[${expression}]`, /Unexpected identifier|missing \] after element list/],
      [`(${expression})`, /Unexpected identifier|missing \) in parenthetical/],
      [`const ${expression} = 1;`, /Missing initializer in const declaration/],
      [`console.log('PI: ' Math.PI);`, /missing \) after argument list/],
      [`callAwait(await "" "");`, /missing \) after argument list/],
    ];

    for (const [wrapperExpression, error] of wrapperExpressions) {
      const { code, signal, stdout, stderr } = await spawnPromisified(process.execPath, [
        '--eval',
        `
          ${wrapperExpression}
          `,
      ]);
      assert.match(stderr, error);
      assert.strictEqual(stdout, '');
      assert.strictEqual(code, 1);
      assert.strictEqual(signal, null);
    }
  });
});
