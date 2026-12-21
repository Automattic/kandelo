// Kandelo copy of Node.js v26.13.0 test/es-module/test-disable-require-module-with-detection.js:
// https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-disable-require-module-with-detection.js
// kandelo-upstream: test/es-module/test-disable-require-module-with-detection.js f179923d5d9ac80332db441c48361cfad7c5fc05fc772d461f8d30b03fa43906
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

// Flags: --no-experimental-require-module
'use strict';

// Tests that --experimental-require-module is not implied by --experimental-detect-module
// and is checked independently.
require('../common');
const assert = require('assert');

// Check that require() still throws SyntaxError for an ambiguous module that's detected to be ESM.
// TODO(joyeecheung): now that --experimental-detect-module is unflagged, it makes more sense
// to either throw ERR_REQUIRE_ESM for require() of detected ESM instead, or add a hint about the
// use of require(esm) to the SyntaxError.

assert.throws(
  () => require('../fixtures/es-modules/loose.js'),
  {
    name: 'SyntaxError',
    message: /(?:Unexpected token 'export'|export declarations may only appear at top level of a module)/,
  });
