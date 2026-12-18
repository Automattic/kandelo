// The PHPT fixture maintenance tests live with its implementation in
// tools/xtask/src/php_test/tests.rs.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { resolvePhpTestRuntime } from "../../scripts/php-test-runtime";

describe("resolvePhpTestRuntime", () => {
  it("uses the explicit executable's packaged extensions and FPM with explicit directory overrides", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-test-runtime-"));
    try {
      const selected = join(root, "selected");
      const overrides = join(root, "overrides");
      mkdirSync(selected);
      mkdirSync(overrides);
      for (const file of ["php.wasm", "php-fpm.wasm", "zip.so", "curl.so"]) {
        writeFileSync(join(selected, file), "selected package");
      }
      writeFileSync(join(overrides, "zip.so"), "explicit side module");

      // No registry or xtask is available beneath this root. An explicit
      // package must be enough to resolve its executable and sibling modules.
      const runtime = resolvePhpTestRuntime(root, {
        PHP_WASM: join(selected, "php.wasm"),
        PHP_EXTENSION_DIR: overrides,
      });
      expect(runtime.phpPath).toBe(join(selected, "php.wasm"));
      expect(runtime.phpFpmPath).toBe(join(selected, "php-fpm.wasm"));
      expect(runtime.extensions.get("curl")).toBe(join(selected, "curl.so"));
      expect(runtime.extensions.get("zip")).toBe(join(overrides, "zip.so"));
      expect(runtime.icuData).toBeUndefined();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
