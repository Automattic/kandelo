interface LockedDependency {
  name: string;
  version: string;
}

export const shellPackageManifest: string;
export function readLockedPackageManifestDependencies(path: string): LockedDependency[];
export function readShellDependencies(path?: string): LockedDependency[];
export function readShellResolverDependencies(path?: string): LockedDependency[];
