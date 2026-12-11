// Device-table-style manifest parser for mkrootfs.
//
// Grammar (one entry per non-blank, non-comment line):
//
//   <path>  <type>  <mode>  [<uid>]  [<gid>]  [key=value ...]
//   archive  url=<path> [base=/prefix] [required=<member>[,<member>...]]
//            [fmode=<octal>]
//            [fmode_policy=fixed|preserve-executable|preserve]
//            [dmode=<octal>] [uid=<n>] [gid=<n>]
//   lazy-archive url=<address> [src=<artifact>] [base=/prefix]
//                required=<member>[,<member>...] [format=zip|zstd]
//                [fmode=<octal>] [fmode_policy=fixed|preserve-executable|preserve]
//                [dmode=<octal>] [uid=<n>] [gid=<n>]
//
// Pass additional fragments to the builder in declaration order. All nodes
// and archive members participate in the combined path collision checks.
// Any entry may specify package=<name> to identify its owning package.
// id=<name> labels an entry for builders that compose several fragments.
// requires=<package>[,<package>...] guards a node in package-selected overlays.
// replaces=<path>[,<path>...] identifies inherited paths an overlay replaces.
// Replacements apply to the imported base, never to another fragment.
// An eager archive may use replaces_archive=<kandelo-lazy:address> to replace
// members of that inherited archive. The overlay must replace every member.
// materialize=in-place installs an eager source into a matching inherited
// standalone lazy inode, keeping its mode, ownership, and aliases.
// archive_member=<kandelo-lazy:address> applies the declared mode and owner
// to an existing regular member of a verified lazy archive in an overlay.
// group=<name> takes the GID for an overlay directory or file from /etc/group
// instead of a numeric GID in the declaration.
// inherit=required checks that a regular file is resident in the base.
// inherit=prefer keeps a resident file and installs an eager source if absent.
// inherit=set:<name> applies that choice to a whole set of related files.
// chmod=always applies the declared directory mode to inherited directories.
// Rust overlay plans selected with path#* apply sections in order. Between
// sections, "# @include relative.kandelo-manifest#section" adds a shared stage.
// The Rust composer also supports these component overlay directives:
//   copy /target image=<artifact> src=/source type=f|d package=<owner>
//        [replaces=/path[,/path...]]
//   remove /path [package=<owner>]
//   replace-archive kandelo-lazy:<address> [package=<owner>]
// These copy resident component entries, remove inherited resident leaves,
// and declare a stage that supplies all members of a deferred base archive.
//
// Where:
//   <type>   one of d (dir), f (file), l (symlink), c (char dev), b (block dev)
//   <mode>   octal, optional leading 0
//   <uid>/<gid>  decimal; both default to 0
//
// Per-type trailing key=value fields:
//   f   src=<repo-relative path>       — override implicit sourceTree/<path>
//   f   lazy_url=<url> lazy_size=<n> [lazy_sha256=<hex>]
//       — URL-backed file stub, fetched on demand
//   f   artifact=<resolver path> [lazy_url=<url>]
//       — resolve built bytes; if lazy_url is present, compute size and digest
//   f   artifact_src=<package-relative path>
//       — override the package staging path when it differs from artifact=
//   d   artifact=<input tree> [artifact_src=<relative path>]
//       — mount a staged directory tree in a product overlay
//       Rust builders also accept tree_modes=default|preserve-executable|preserve
//       and tree_symlinks=reject|preserve|dereference on these directories.
//       tree_exclude=<relative paths, directory/ contents, or *.suffix>
//       omits matching entries from a staged tree before checking collisions.
//   l   target=<symlink target path>   — required
//   c|b major=<n>  minor=<n>           — both required
//
// Archive directive fields:
//   url=<path>                        — required; ZIP to ingest
//   base=<absolute mount prefix>       — defaults to "/"; must be absolute
//   fmode=<octal>                      — file mode for archive entries (default 0644)
//   fmode_policy=<policy>              — fixed, preserve-executable or preserve
//   required=<member>[,<member>...]    — regular members the archive must contain
//   dmode=<octal>                      — directory mode (default 0755)
//   uid=<n>  gid=<n>                   — owner applied to all entries (default 0:0)
//
// Lazy archives are indexed from a local built artifact. src= defaults to
// url= with the kandelo-lazy: prefix removed. ZIP permissions are preserved
// unless fmode/dmode are supplied. A standalone zstd file takes exactly one
// required member and defaults to mode 0755. Digests and sizes are computed
// from the exact bytes indexed at build time.
//
// Comments start with `#` and run to end of line. The `#` is only
// treated as a comment when it appears at the start of a line or is
// preceded by whitespace, so values like `url=./x.zip#frag` are
// preserved. Leading/trailing whitespace on each line is stripped.
// Blank lines are skipped.
// Image composers can select a stage headed by "# @section <name>".
// Parsing a whole manifest treats these headings as comments.

export type NodeType = "d" | "f" | "l" | "c" | "b";
export type ArchiveFileModePolicy = "fixed" | "preserve-executable" | "preserve";

export interface ManifestNode {
  kind: "node";
  path: string;
  type: NodeType;
  mode: number;
  uid: number;
  gid: number;
  group?: string;
  /** 1-indexed line number in the source manifest; used for downstream error reporting. */
  lineNumber: number;
  source?: string;
  src?: string;
  artifact?: string;
  artifactSource?: string;
  treeExclude?: string[];
  requires?: string[];
  package?: string;
  id?: string;
  replaces?: string[];
  materialize?: "in-place";
  inherit?: string;
  chmod?: "always";
  archiveMember?: string;
  lazyUrl?: string;
  lazySize?: number;
  /**
   * The SHA-256 the fetched bytes must hash to, as 64 lowercase hex
   * characters. Optional: a manifest written before the field existed carries
   * none, and such a file is fetched with its length as the only check — which
   * is what every lazy binary had until the image format gained somewhere to
   * put a digest.
   */
  lazyDigest?: string;
  target?: string;
  major?: number;
  minor?: number;
}

export interface ManifestArchive {
  kind: "archive" | "lazy-archive";
  url: string;
  base: string;
  fmode?: number;
  fmodePolicy: ArchiveFileModePolicy;
  package?: string;
  id?: string;
  replaces?: string[];
  replacesArchive?: string;
  src?: string;
  requiredMembers?: string[];
  format?: "zip" | "zstd";
  dmode?: number;
  uid: number;
  gid: number;
  /** 1-indexed line number in the source manifest; used for downstream error reporting. */
  lineNumber: number;
  source?: string;
}

export type ManifestEntry = ManifestNode | ManifestArchive;

const VALID_TYPES = new Set<NodeType>(["d", "f", "l", "c", "b"]);

export function parseManifest(text: string, sourcePath?: string): ManifestEntry[] {
  const entries: ManifestEntry[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const stripped = lines[i].replace(/(^|\s)#.*$/, "").trim();
    if (!stripped) continue;
    const lineNumber = i + 1;
    const tokens = stripped.split(/\s+/);
    if (tokens[0] === "archive" || tokens[0] === "lazy-archive") {
      entries.push(parseArchive(tokens[0], tokens.slice(1), lineNumber, sourcePath));
      continue;
    }
    entries.push(parseNode(tokens, lineNumber, sourcePath));
  }
  return entries;
}

/** Read one named install stage while retaining the manifest's line numbers. */
export function parseManifestSection(text: string, section: string, sourcePath: string): ManifestEntry[] {
  let selected = false;
  let found = false;
  const lines = text.split("\n").map((line, index) => {
    const heading = /^\s*#\s+@section\s+([\w-]+)\s*$/.exec(line);
    if (heading) {
      selected = heading[1] === section;
      if (selected && found) throw err(index + 1, sourcePath, `duplicate section ${section}`);
      found ||= selected;
    } else if (/^\s*#\s+@include(?:\s|$)/.test(line)) {
      selected = false;
    }
    return selected ? line : "";
  });
  if (!found) throw new Error(`${sourcePath}: missing section ${section}`);
  return parseManifest(lines.join("\n"), sourcePath);
}

function parseArchive(
  kind: ManifestArchive["kind"],
  tokens: string[],
  lineNumber: number,
  sourcePath: string | undefined,
): ManifestArchive {
  const archive: ManifestArchive = {
    kind,
    url: "",
    base: "/",
    ...(kind === "archive" ? { fmode: 0o644, dmode: 0o755 } : {}),
    fmodePolicy: "fixed",
    uid: 0,
    gid: 0,
    lineNumber,
  };
  let urlSeen = false;
  let baseSeen = false;
  const seen = new Set<string>();
  for (const tok of tokens) {
    const eq = tok.indexOf("=");
    if (eq <= 0) {
      throw err(lineNumber, sourcePath, `bad archive field "${tok}" (expected key=value)`);
    }
    const key = tok.slice(0, eq);
    const value = tok.slice(eq + 1);
    if (seen.has(key)) throw err(lineNumber, sourcePath, `duplicate archive field "${key}"`);
    seen.add(key);
    switch (key) {
      case "id":
        archive.id = parseName(key, value, lineNumber, sourcePath);
        break;
      case "replaces":
        archive.replaces = parseReplacements(value, lineNumber, sourcePath);
        break;
      case "replaces_archive": {
        const prefix = "kandelo-lazy:";
        const path = value.slice(prefix.length);
        if (kind !== "archive" || !value.startsWith(prefix) || path[1] === ":" ||
            /\p{Cc}/u.test(path) || !isRelativeArchivePath(path)) {
          throw err(lineNumber, sourcePath, "replaces_archive= expects an eager archive and a kandelo-lazy: reference");
        }
        archive.replacesArchive = value;
        break;
      }
      case "package":
        archive.package = parseName("package", value, lineNumber, sourcePath);
        break;
      case "src":
        if (kind !== "lazy-archive" || !value) throw err(lineNumber, sourcePath, "src= requires a lazy archive and a nonempty artifact path");
        archive.src = value;
        break;
      case "required":
        archive.requiredMembers = value.split(",");
        if (new Set(archive.requiredMembers).size !== archive.requiredMembers.length ||
            archive.requiredMembers.some((member) => !isRelativeArchivePath(member))) {
          throw err(lineNumber, sourcePath, "required= must list unique canonical relative member paths");
        }
        break;
      case "format":
        if (kind !== "lazy-archive" || (value !== "zip" && value !== "zstd")) {
          throw err(lineNumber, sourcePath, "lazy archive format= must be zip or zstd");
        }
        archive.format = value;
        break;
      case "url":
        archive.url = value;
        urlSeen = true;
        break;
      case "base":
        archive.base = value;
        baseSeen = true;
        break;
      case "fmode":
        archive.fmode = parseOctal(value, lineNumber, sourcePath, "fmode");
        break;
      case "fmode_policy":
        archive.fmodePolicy = parseArchiveFileModePolicy(
          value,
          lineNumber,
          sourcePath,
        );
        break;
      case "dmode":
        archive.dmode = parseOctal(value, lineNumber, sourcePath, "dmode");
        break;
      case "uid":
        archive.uid = parseDecimal(value, lineNumber, sourcePath, "uid");
        break;
      case "gid":
        archive.gid = parseDecimal(value, lineNumber, sourcePath, "gid");
        break;
      default:
        throw err(lineNumber, sourcePath, `unknown archive field "${key}"`);
    }
  }
  if (!urlSeen) {
    throw err(lineNumber, sourcePath, "archive requires url=");
  }
  if (archive.url === "") {
    throw err(lineNumber, sourcePath, "archive has empty url=");
  }
  if (baseSeen && archive.base === "") {
    throw err(lineNumber, sourcePath, "archive has empty base=");
  }
  if (!archive.base.startsWith("/")) {
    throw err(
      lineNumber,
      sourcePath,
      `archive base= must be absolute, got "${archive.base}"`,
    );
  }
  if (kind === "lazy-archive") {
    if (!archive.requiredMembers) throw err(lineNumber, sourcePath, "lazy-archive requires required=");
    if (archive.format === "zstd" &&
        (archive.requiredMembers.length !== 1 || !archive.url.endsWith(".zst"))) {
      throw err(lineNumber, sourcePath, "format=zstd requires a .zst URL and exactly one required member");
    }
    if (archive.fmodePolicy === "preserve-executable" &&
        (archive.fmode === undefined || archive.format === "zstd")) {
      throw err(lineNumber, sourcePath, "lazy-archive fmode_policy=preserve-executable requires fmode= and ZIP format");
    }
  }
  return archive;
}

function isRelativeArchivePath(path: string): boolean {
  return !/[\\\0]/.test(path) && !/^[A-Za-z]:\//.test(path) &&
    path.split("/").every(part => part && part !== "." && part !== "..");
}

function isTreeExclusion(pattern: string): boolean {
  if (pattern.startsWith("*")) return /^\*\.[^/\\*\0]+$/.test(pattern);
  const path = pattern.replace(/\/$/, "");
  return !path.includes("*") && path[1] !== ":" && isRelativeArchivePath(path);
}

/** Match a path below the staged tree's root before opening the entry. */
export function matchesTreeExclusion(relative: string, pattern: string): boolean {
  if (pattern.startsWith("*")) return relative.endsWith(pattern.slice(1));
  if (pattern.endsWith("/")) return relative.startsWith(pattern);
  return relative === pattern;
}

function parseArchiveFileModePolicy(
  value: string,
  lineNumber: number,
  sourcePath: string | undefined,
): ArchiveFileModePolicy {
  if (value === "fixed" || value === "preserve-executable" || value === "preserve") {
    return value;
  }
  throw err(
    lineNumber,
    sourcePath,
    `invalid fmode_policy "${value}" (expected fixed, preserve-executable or preserve)`,
  );
}

function parseNode(tokens: string[], lineNumber: number, sourcePath: string | undefined): ManifestNode {
  if (tokens.length < 3) {
    throw err(lineNumber, sourcePath, `expected at least <path> <type> <mode>, got "${tokens.join(" ")}"`);
  }
  const [path, type, modeStr, ...extras] = tokens;
  const uidStr = extras[0]?.includes("=") ? undefined : extras.shift();
  const gidStr = extras[0]?.includes("=") ? undefined : extras.shift();
  if (!path.startsWith("/")) {
    throw err(lineNumber, sourcePath, `path must be absolute, got "${path}"`);
  }
  if (!VALID_TYPES.has(type as NodeType)) {
    throw err(lineNumber, sourcePath, `unknown type "${type}" (expected d, f, l, c, or b)`);
  }
  const node: ManifestNode = {
    kind: "node",
    path,
    type: type as NodeType,
    mode: parseOctal(modeStr, lineNumber, sourcePath, "mode"),
    uid: uidStr !== undefined ? parseDecimal(uidStr, lineNumber, sourcePath, "uid") : 0,
    gid: gidStr !== undefined ? parseDecimal(gidStr, lineNumber, sourcePath, "gid") : 0,
    lineNumber,
  };
  const seen = new Set<string>();
  for (const extra of extras) {
    const eq = extra.indexOf("=");
    if (eq <= 0) {
      throw err(lineNumber, sourcePath, `bad extra field "${extra}" (expected key=value)`);
    }
    const key = extra.slice(0, eq);
    const value = extra.slice(eq + 1);
    if (seen.has(key)) throw err(lineNumber, sourcePath, `duplicate field "${key}"`);
    seen.add(key);
    switch (key) {
      case "id": node.id = parseName(key, value, lineNumber, sourcePath); break;
      case "replaces": node.replaces = parseReplacements(value, lineNumber, sourcePath); break;
      case "materialize":
        if (value !== "in-place") throw err(lineNumber, sourcePath, "expected materialize=in-place");
        node.materialize = value;
        break;
      case "archive_member": node.archiveMember = value; break;
      case "inherit":
        if (value !== "required" && value !== "prefer" && !/^set:[a-z0-9][a-z0-9._-]*$/.test(value)) {
          throw err(lineNumber, sourcePath, "expected inherit=required, inherit=prefer, or inherit=set:<name>");
        }
        node.inherit = value;
        break;
      case "chmod":
        if (value !== "always" || type !== "d") {
          throw err(lineNumber, sourcePath, "chmod=always applies to a directory");
        }
        node.chmod = value;
        break;
      case "group": node.group = parseName(key, value, lineNumber, sourcePath); break;
      case "package": node.package = parseName("package", value, lineNumber, sourcePath); break;
      case "requires":
        node.requires = value.split(",").map(name => parseName(key, name, lineNumber, sourcePath));
        if (new Set(node.requires).size !== node.requires.length) {
          throw err(lineNumber, sourcePath, "requires= repeats a package");
        }
        break;
      case "artifact": node.artifact = value; break;
      case "artifact_src": node.artifactSource = value; break;
      case "tree_exclude": node.treeExclude = value.split(","); break;
      case "src": node.src = value; break;
      case "lazy_url": node.lazyUrl = value; break;
      case "lazy_size": node.lazySize = parseDecimal(value, lineNumber, sourcePath, "lazy_size"); break;
      case "lazy_sha256": node.lazyDigest = value; break;
      case "target": node.target = value; break;
      case "major": node.major = parseDecimal(value, lineNumber, sourcePath, "major"); break;
      case "minor": node.minor = parseDecimal(value, lineNumber, sourcePath, "minor"); break;
      default:
        throw err(lineNumber, sourcePath, `unknown field "${key}"`);
    }
  }
  if (node.group && (gidStr !== undefined || (node.type !== "d" && node.type !== "f"))) {
    throw err(lineNumber, sourcePath, "group= requires a directory or file without a numeric GID");
  }
  validateRequiredExtras(node, lineNumber, sourcePath);
  return node;
}

function validateRequiredExtras(node: ManifestNode, lineNumber: number, sourcePath: string | undefined): void {
  if (node.type === "l") {
    if (node.target === undefined) {
      throw err(lineNumber, sourcePath, `symlink "${node.path}" requires target=`);
    }
    if (node.target === "") {
      throw err(lineNumber, sourcePath, `symlink "${node.path}" has empty target=`);
    }
  }
  if (node.src === "") {
    throw err(lineNumber, sourcePath, `"${node.path}" has empty src=`);
  }
  if (node.materialize && (node.type !== "f" || (!node.src && !node.artifact) ||
      node.lazyUrl !== undefined || node.lazySize !== undefined || node.lazyDigest !== undefined || node.replaces)) {
    throw err(lineNumber, sourcePath, "materialize=in-place requires an eager src= or artifact= file without replaces=");
  }
  if (node.inherit !== undefined && (
    node.type !== "f" || node.group !== undefined || node.replaces || node.materialize ||
    node.archiveMember !== undefined || node.lazyUrl !== undefined || node.lazySize !== undefined ||
    node.lazyDigest !== undefined ||
    (node.inherit === "required" ? !!(node.src || node.artifact) : !(node.src || node.artifact))
  )) {
    throw err(lineNumber, sourcePath,
      "inherit=required needs a file with no source; inherit=prefer or inherit=set:<name> needs an eager source");
  }
  if (node.chmod && node.artifact) {
    throw err(lineNumber, sourcePath, "chmod=always applies to a plain directory");
  }
  if (node.archiveMember !== undefined && (
    node.type !== "f" || !/^kandelo-lazy:.+$/.test(node.archiveMember) || !node.package ||
    node.src !== undefined || node.artifact !== undefined || node.lazyUrl !== undefined ||
    node.lazySize !== undefined || node.lazyDigest !== undefined || node.replaces ||
    node.target !== undefined || node.major !== undefined || node.minor !== undefined
  )) {
    throw err(lineNumber, sourcePath, "archive_member= requires a kandelo-lazy: address and package= on a metadata-only file");
  }
  if (node.requires && !node.package) {
    throw err(lineNumber, sourcePath, "requires= needs an owning package=");
  }
  if (node.artifactSource !== undefined && (!node.artifact || !node.package ||
      /[\\\0]/.test(node.artifactSource) ||
      node.artifactSource.split("/").some(part => !part || part === "." || part === ".."))) {
    throw err(lineNumber, sourcePath, "artifact_src= requires a canonical package-relative path, artifact=, and package=");
  }
  if (node.treeExclude && (node.type !== "d" || !node.artifact || !node.package ||
      !node.treeExclude.every(isTreeExclusion))) {
    throw err(lineNumber, sourcePath, "tree_exclude= requires a named staged tree and canonical paths or suffixes");
  }
  if (node.artifact !== undefined && (!node.artifact || (node.type !== "f" && node.type !== "d") || node.src !== undefined ||
      node.lazySize !== undefined || node.lazyDigest !== undefined)) {
    throw err(lineNumber, sourcePath, "artifact= requires a file or directory and cannot be combined with src=, lazy_size= or lazy_sha256=");
  }
  if (node.lazyDigest !== undefined && node.lazyUrl === undefined) {
    throw err(lineNumber, sourcePath, "lazy_sha256= requires lazy_url=");
  }
  if (node.lazyUrl !== undefined || node.lazySize !== undefined) {
    if (node.type !== "f") {
      throw err(lineNumber, sourcePath, `lazy_url=/lazy_size= only apply to regular files`);
    }
    if (node.src !== undefined) {
      throw err(lineNumber, sourcePath, `"${node.path}" cannot combine src= with lazy_url=`);
    }
    if (node.lazyUrl === undefined) {
      throw err(lineNumber, sourcePath, `"${node.path}" requires lazy_url= with lazy_size=`);
    }
    if (node.lazyUrl === "") {
      throw err(lineNumber, sourcePath, `"${node.path}" has empty lazy_url=`);
    }
    if (node.lazyDigest !== undefined && !/^[0-9a-f]{64}$/.test(node.lazyDigest)) {
      // Refused rather than ignored. A malformed digest silently becoming "no
      // digest" would turn a typo into an unverified setuid binary, and the
      // whole value of this field is that its absence is deliberate.
      throw err(lineNumber, sourcePath, `"${node.path}" has a lazy_sha256= that is not 64 lowercase hex characters`);
    }
    if (node.lazySize === undefined && node.artifact === undefined) {
      throw err(lineNumber, sourcePath, `"${node.path}" requires lazy_size= with lazy_url=`);
    }
    // Set-ID on bytes this image cannot vouch for. Refused in the manifest,
    // which is the earliest place it is expressible and the place a person can
    // fix it. The kernel meets the same combination as a property of an image
    // already handed to it and demotes the bits instead of refusing the image,
    // because refusing lets one bad entry deny a whole boot — the same split
    // `KandeloImageFs.registerArchiveMember` makes, for the same reason.
    //
    // `lazy_size=` is not a substitute for `lazy_sha256=`: a substituting host,
    // a poisoned cache or a network position supplies a different file of the
    // right length for free, and it then runs as root inside the guest.
    if ((node.mode & 0o6000) !== 0 && node.lazyDigest === undefined && node.artifact === undefined) {
      throw err(
        lineNumber,
        sourcePath,
        `"${node.path}" is mode ${node.mode.toString(8)} (set-ID) and lazy, `
          + "but has no lazy_sha256=. Deferred bytes cannot be vouched for by "
          + "length alone. Add lazy_sha256=, ship it resident with src=, or "
          + "drop the set-ID bits.",
      );
    }
  }
  if (node.type === "c" || node.type === "b") {
    if (node.major === undefined) {
      throw err(lineNumber, sourcePath, `device "${node.path}" requires major=`);
    }
    if (node.minor === undefined) {
      throw err(lineNumber, sourcePath, `device "${node.path}" requires minor=`);
    }
  }
}

function parseName(key: string, value: string, lineNumber: number, sourcePath: string | undefined): string {
  const pattern = key === "id" ? /^[A-Za-z0-9][A-Za-z0-9._-]*$/ : /^[a-z0-9][a-z0-9._-]*$/;
  if (!pattern.test(value)) {
    throw err(lineNumber, sourcePath, `invalid ${key} "${value}"`);
  }
  return value;
}

function parseReplacements(value: string, lineNumber: number, sourcePath: string | undefined): string[] {
  const paths = value.split(",");
  if (new Set(paths).size !== paths.length || paths.some(path =>
    !path.startsWith("/") || /[\\\0]/.test(path) ||
    path.slice(1).split("/").some(part => !part || part === "." || part === ".."))) {
    throw err(lineNumber, sourcePath, "replaces= must list unique canonical absolute paths below /");
  }
  return paths;
}

function parseOctal(s: string, lineNumber: number, sourcePath: string | undefined, field: string): number {
  if (!/^[0-7]+$/.test(s)) {
    throw err(lineNumber, sourcePath, `invalid octal ${field} "${s}"`);
  }
  return parseInt(s, 8);
}

function parseDecimal(s: string, lineNumber: number, sourcePath: string | undefined, field: string): number {
  if (!/^[0-9]+$/.test(s)) {
    throw err(lineNumber, sourcePath, `invalid integer ${field} "${s}"`);
  }
  return parseInt(s, 10);
}

function err(lineNumber: number, sourcePath: string | undefined, msg: string): Error {
  const prefix = sourcePath ? `${sourcePath} line ${lineNumber}` : `manifest line ${lineNumber}`;
  return new Error(`${prefix}: ${msg}`);
}
