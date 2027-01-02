const PREFIX = { wasm32: "wasm32-kandelo", wasm64: "wasm64-kandelo" };

/** An SDK tool's name, such as `wasm32-kandelo-cc`, for a test that chooses the
 * architecture at run time. */
export function sdkTool(arch: keyof typeof PREFIX, tool: string): string {
  return `${PREFIX[arch]}-${tool}`;
}
