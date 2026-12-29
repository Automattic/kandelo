import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

// Small Wasm modules are in the source as text, because a Worker's bundle
// cannot assemble them. That each is what its .wat says is checked where Rust
// is built (tools/xtask/src/direct_wasm.rs).
const SOURCES = new URL("../src/", import.meta.url);

const embedded = readdirSync(SOURCES, { recursive: true, encoding: "utf8" })
  .filter((file) => file.endsWith(".ts"))
  .flatMap((file) => [...readFileSync(new URL(file, SOURCES), "utf8")
    .matchAll(/const (\w+_BASE64)\s*=\s*"([^"]*)"/g)].map(([, name, text]) => ({ file, name: name!, text: text! })));

describe("Wasm modules in the source", () => {
  it("are found", () => {
    expect(embedded.map(({ name }) => name)).toContain("BRIDGE32_BASE64");
  });

  it.each(embedded)("$name is a module", ({ text }) => {
    const bytes = Uint8Array.from(atob(text), (character) => character.charCodeAt(0));
    expect(WebAssembly.validate(bytes)).toBe(true);
  });
});
