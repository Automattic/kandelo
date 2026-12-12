import { existsSync, readdirSync, statSync } from "node:fs";
import { basename, delimiter, dirname, join, resolve } from "node:path";
import { readPackageRuntimeFileContract, resolvePackageRuntimeFile } from "./package-runtime-file";

export interface PhpTestIcuData {
  artifact: string;
  guestPath: string;
  hostPath: string;
  mode: number;
}

export function normalizePhpExtensionName(extension: string): string {
  const name = extension.trim().toLowerCase();
  if (name === "zend opcache") return "opcache";
  return name.replace(/^(?:php_)?(.+?)(?:\.so)?$/, "$1");
}

export function resolvePhpTestRuntime(repoRoot: string, env = process.env): {
  phpPath: string;
  phpFpmPath: string | undefined;
  extensions: Map<string, string>;
  icuData: PhpTestIcuData | undefined;
} {
  const packageDir = env.WASM_POSIX_DEP_PHP_DIR;
  const explicitPhp = env.PHP_WASM ?? (packageDir === undefined ? undefined : join(packageDir, "php.wasm"));
  // An explicitly selected executable owns the default runtime files beside
  // it. Do not replace those files with a different package's resolver tier.
  const installed = explicitPhp === undefined
    ? resolvePackageRuntimeFile(repoRoot, "php", "icu.dat")
    : undefined;
  const phpPath = resolve(
    explicitPhp ?? installed?.closureHostPaths.get("php/php.wasm") ??
      join(repoRoot, "packages/registry/php/php-src/sapi/cli/php"),
  );
  if (!existsSync(phpPath) || !statSync(phpPath).isFile()) {
    throw new Error(`PHP executable not found at ${phpPath}. Build the php package first.`);
  }

  const extensions = new Map<string, string>();
  const addExtensionDirectory = (directory: string): void => {
    if (!existsSync(directory)) return;
    for (const file of readdirSync(directory).sort()) {
      if (file.endsWith(".so")) {
        extensions.set(normalizePhpExtensionName(file), resolve(directory, file));
      }
    }
  };
  addExtensionDirectory(dirname(phpPath));
  for (const [mirror, hostPath] of installed?.closureHostPaths ?? []) {
    if (mirror.endsWith(".so")) {
      extensions.set(normalizePhpExtensionName(basename(mirror)), hostPath);
    }
  }
  for (const dir of (env.PHP_EXTENSION_DIR ?? "").split(delimiter)) {
    if (dir.trim()) addExtensionDirectory(dir.trim());
  }

  const defaultFpm = installed?.closureHostPaths.get("php/php-fpm.wasm") ??
    join(dirname(phpPath), "php-fpm.wasm");
  const phpFpmPath = env.PHP_FPM_WASM !== undefined
    ? resolve(env.PHP_FPM_WASM)
    : existsSync(defaultFpm) ? defaultFpm : undefined;

  let icuData: PhpTestIcuData | undefined;
  const intl = extensions.get("intl");
  if (intl !== undefined) {
    const contract = installed ?? readPackageRuntimeFileContract(repoRoot, "php", "icu.dat");
    const hostPath = [
      join(dirname(intl), contract.artifact),
      installed?.hostPath ?? join(dirname(phpPath), contract.artifact),
    ].find(path => existsSync(path));
    if (hostPath === undefined) {
      throw new Error(`PHP extension ${intl} requires its declared ${contract.artifact} runtime file`);
    }
    const { artifact, guestPath, mode } = contract;
    icuData = { artifact, guestPath, hostPath, mode };
  }

  return { phpPath, phpFpmPath, extensions, icuData };
}
