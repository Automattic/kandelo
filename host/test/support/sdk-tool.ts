const PREFIX = { wasm32: "wasm32posix", wasm64: "wasm64posix" };

/** An SDK tool's name, such as `wasm32posix-cc`, for a test that chooses the
 * architecture at run time. */
export function sdkTool(arch: keyof typeof PREFIX, tool: string): string {
  return `${PREFIX[arch]}-${tool}`;
}
