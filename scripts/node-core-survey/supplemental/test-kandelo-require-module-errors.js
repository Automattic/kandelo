// Kandelo copy of Node.js v26.13.0 test/es-module/test-require-module-errors.js:
// https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-require-module-errors.js
// kandelo-upstream: test/es-module/test-require-module-errors.js d268d4ceca49b52395b39379b2d01ccecf7793917eb6c414d07ec94391e92247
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

// Flags: --experimental-require-module
'use strict';

require('../common');
const assert = require('assert');
const { spawnSyncAndExit } = require('../common/child_process');
const fixtures = require('../common/fixtures');

spawnSyncAndExit(process.execPath, [
  '--experimental-require-module',
  fixtures.path('es-modules/require-syntax-error.cjs'),
], {
  status: 1,
  signal: null,
  stderr(output) {
    assert.match(output, /var foo bar;/);
    assert.match(output, /SyntaxError: (?:Unexpected identifier 'bar'|unexpected token: identifier)/);
    return true;
  },
});

spawnSyncAndExit(process.execPath, [
  '--experimental-require-module',
  fixtures.path('es-modules/require-reference-error.cjs'),
], {
  status: 1,
  signal: null,
  trim: true,
  stdout: 'executed',
  stderr(output) {
    assert.match(output, /module\.exports = { hello: 'world' };/);
    assert.match(output, /ReferenceError: module is not defined/);
    return true;
  },
});

spawnSyncAndExit(process.execPath, [
  '--experimental-require-module',
  fixtures.path('es-modules/require-throw-error.cjs'),
], {
  status: 1,
  signal: null,
  stderr(output) {
    assert.match(output, /throw new Error\('test'\);/);
    assert.match(output, /Error: test/);
    return true;
  },
});
