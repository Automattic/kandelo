// Kandelo copy of Node.js v26.13.0 test/es-module/test-require-module-dont-detect-cjs.js:
// https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-require-module-dont-detect-cjs.js
// kandelo-upstream: test/es-module/test-require-module-dont-detect-cjs.js 5071761c7a4ef9e14a81c8d6c2c26abf2e3af7521a9c3d047935d43d835cadc8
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

assert.throws(() => {
  require('../fixtures/es-modules/es-note-unexpected-export-1.cjs');
}, {
  message: /(?:Unexpected token 'export'|export declarations may only appear at top level of a module)/,
});
