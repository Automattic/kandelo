// The offer of a copy that was made in the desktop, rendered. Clicks and the
// end of the offer are exercised in a browser (kandelo-sway-clipboard.spec.ts).
import assert from "node:assert/strict";
import { test } from "node:test";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { DesktopCopyToast } from "./DesktopCopyToast";
import type { ClipboardState } from "../../../../../web-libs/kandelo-session/src/clipboard-paste";

const render = (state: ClipboardState, pointerLocked = false) =>
  renderToStaticMarkup(React.createElement(DesktopCopyToast, { state, pointerLocked, copy: async () => {} }));

test("a copy nobody asked for is offered, and nothing else is", () => {
  const offered = render({ agent: true, copy: 3 });
  assert.match(offered, /Text copied in the desktop/);
  assert.match(offered, /<button[^>]*>Copy to your device<\/button>/);
  assert.doesNotMatch(offered, /Esc/);
  assert.match(render({ agent: true, copy: 3 }, true), /Press Esc to get your pointer/);
  assert.equal(render({ agent: true, copy: null }), "");
  assert.equal(render({ agent: false, copy: null }), "");
});
