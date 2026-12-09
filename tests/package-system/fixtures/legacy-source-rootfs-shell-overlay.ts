import { lazyFileReference, registerManifestLazyFile } from "../../../tools/mkrootfs/src/lazy-file.ts";
import type { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { populateShellRuntimeLayout } from "../../../images/vfs/scripts/shell-runtime-layout";
import { installPackageSessionFiles } from "../../../images/vfs/scripts/package-session-files";
import { registerShellRustSdkManifest } from "../../../images/vfs/scripts/shell-rust-sdk-manifest";
import { imageFileStat, registerResolvedProgramOriginal, type ProgramOriginalImageOptions } from "../../../images/vfs/scripts/program-originals";
import { symlink } from "../../../host/src/vfs/image-helpers";
import { readShellManifestFragment } from "../../../images/vfs/lib/init/shell-manifest-files";
import { installManifestNodes } from "../../../images/vfs/scripts/install-manifest-nodes";
import { SHELL_ARCHIVE_SYMLINKS, SHELL_LAZY_BINARY_SPECS, displaceBasePlaceholders, shellLazySpecDependency, shellLazySpecDisplaces } from "../../../images/vfs/lib/init/shell-program-manifests";
import {
  installNethackGames,
  populateTerminfoDatabase,
  registerDeclaredShellLazyArchive,
  registerShellProfileScripts,
  SHELL_LAZY_ARCHIVE_SPECS,
  type ShellLazyArchiveResolver,
} from "../../../images/vfs/scripts/shell-lazy-archives";
import { SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS } from "../../../images/vfs/scripts/shell-optional-packages";

/** Add the package-owned interactive toolset to an imported rootfs image. */
export function populateSourceRootfsShellOverlay(
  fs: KandeloImageFs,
  resolveArtifact: ShellLazyArchiveResolver,
  options: ProgramOriginalImageOptions = {},
): void {
  const includes = options.includesPackage ?? (() => true);
  const inheritedArchives = new Map(fs.lazyEntries().archives.map(entry => [entry.archiveId, entry.uri]));
  populateShellRuntimeLayout(fs);
  installPackageSessionFiles(fs, resolveArtifact, includes);

  // WHY: every ncurses/termcap-linked guest program resolves $TERM against
  // /usr/share/terminfo on every run, so the shared database must be present
  // from boot rather than fetched lazily like the archives below.
  populateTerminfoDatabase(fs, resolveArtifact);

  // Starting the optional logger must not delay login if its package is absent.
  installManifestNodes(fs, readShellManifestFragment("init"));

  for (const spec of SHELL_LAZY_BINARY_SPECS) {
    const dependency = shellLazySpecDependency(spec);
    if (!includes(dependency)) continue;
    displaceBasePlaceholders(fs, shellLazySpecDisplaces(spec));
    const existing = imageFileStat(fs, spec.vfsPath);
    if (existing !== null && !options.existingProgramDependencies?.has(dependency)) continue;
    const source = resolveArtifact(spec.resolverPath, dependency);
    const program = registerResolvedProgramOriginal(fs, spec.resolverPath, dependency, source, spec.vfsPath, options.resolveOriginal);
    if (existing === null) {
      registerManifestLazyFile(fs, { path: spec.vfsPath, mode: spec.mode },
        lazyFileReference(spec.url, program));
    }
    for (const alias of spec.symlinks) {
      symlink(fs, spec.vfsPath, alias);
    }
  }

  // Only an archive carried by the imported image can satisfy an existing
  // declaration. A second fragment claiming a path already installed by the
  // overlay must go through the collision check.
  // Optional archives (shell-optional-packages.ts) install the same way when a
  // partial selection names them; the canonical selection never includes one.
  for (const spec of [...SHELL_LAZY_ARCHIVE_SPECS, ...SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS]) {
    if (!includes(spec.dependency)) continue;
    const members = spec.manifest?.requiredMembers ?? [spec.requiredMember];
    const inherited = members.every(member => {
      const stat = imageFileStat(fs, `${spec.mountPrefix}${member}`);
      return stat?.deferred && inheritedArchives.get(stat.archiveId) === spec.archiveUrl;
    });
    if (!inherited) registerDeclaredShellLazyArchive(fs, spec, resolveArtifact);
  }
  if (includes("nethack-browser-bundle")) installNethackGames(fs);

  for (const link of SHELL_ARCHIVE_SYMLINKS) {
    if (includes(link.dependency)) symlink(fs, link.target, link.path);
  }

  // Every /etc/profile.d script this image ships, from the one list both
  // shell-family builders call. Listing individual registrations here is what
  // let the maker account's identity script ship in the layered base image
  // but not in this one.
  registerShellProfileScripts(fs, includes);
  registerShellRustSdkManifest(fs, resolveArtifact, includes);
}
