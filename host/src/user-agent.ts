/**
 * Whether a browser user agent names a WebKit browser, whose engine is
 * JavaScriptCore on every platform it ships.
 *
 * Chromium and Firefox both advertise "Safari"; only the absence of their own
 * tokens identifies real WebKit. Engine-specific host behavior keys on this
 * one check so every JavaScriptCore boundary follows the same detection.
 *
 * WHY its own module, with no imports: the GPU worker (`kgpu/gpu-worker.ts`)
 * reaches it through `dri/vblank-frames.ts`, and Node loads that worker
 * through type stripping, which resolves only explicit `.ts` specifiers.
 */
export function isJavaScriptCoreUserAgent(
  userAgent: string | undefined,
): userAgent is string {
  return userAgent !== undefined && /Safari/.test(userAgent) &&
    !/Chrome|Chromium|Android|Firefox/.test(userAgent);
}

/**
 * Whether the JavaScript engine is JavaScriptCore: a WebKit browser, or Bun.
 * For engine defects. Browser policy, such as memory budgets, keys on
 * `isJavaScriptCoreUserAgent` instead.
 */
export function isJavaScriptCoreRuntime(userAgent: string | undefined): boolean {
  return userAgent !== undefined
    && (/\bBun\//.test(userAgent) || isJavaScriptCoreUserAgent(userAgent));
}
