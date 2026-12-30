// Shared skopeo scenario for the Node.js and browser hosts. Both hosts boot
// the same image, run the same commands and judge the results with the same
// checks, so a divergence between hosts is a host defect, not a test one.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import { gzipSync } from "node:zlib";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";

export const SKOPEO_PATH = "/usr/bin/skopeo";
export const SKOPEO_ENV = ["HOME=/tmp", "TMPDIR=/tmp", "PATH=/usr/bin:/bin"];

const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

/** A one-file ustar archive. */
function tarWithFile(name: string, content: string): Uint8Array {
  const data = Buffer.from(content);
  const header = Buffer.alloc(512);
  const field = (offset: number, length: number, value: string) =>
    header.write(value.padEnd(length, "\0").slice(0, length), offset, "latin1");
  const octal = (offset: number, length: number, value: number) =>
    field(offset, length, value.toString(8).padStart(length - 1, "0"));
  field(0, 100, name);
  octal(100, 8, 0o644);
  octal(108, 8, 0);
  octal(116, 8, 0);
  octal(124, 12, data.length);
  octal(136, 12, 0);
  field(148, 8, " ".repeat(8));
  field(156, 1, "0");
  field(257, 8, "ustar\u000000");
  let checksum = 0;
  for (const byte of header) checksum += byte;
  field(148, 8, `${checksum.toString(8).padStart(6, "0")}\0 `);
  const padding = Buffer.alloc((512 - (data.length % 512)) % 512);
  return Buffer.concat([header, data, padding, Buffer.alloc(1024)]);
}

export interface Blob {
  digest: string;
  hex: string;
  bytes: Uint8Array;
}

/** A single-manifest image: the bytes a layout or a registry serves. */
export interface ProbeImage {
  manifest: Blob;
  config: Blob;
  layer: Blob;
}

function blob(bytes: Uint8Array): Blob {
  const hex = sha256(bytes);
  return { digest: `sha256:${hex}`, hex, bytes };
}

export function probeImage(): ProbeImage {
  const layer = blob(gzipSync(tarWithFile("hello.txt", "hello from Kandelo\n")));
  const config = blob(Buffer.from(JSON.stringify({
    architecture: "wasm32",
    os: "kandelo",
    rootfs: { type: "layers", diff_ids: [] },
  })));
  const manifest = blob(Buffer.from(JSON.stringify({
    schemaVersion: 2,
    mediaType: "application/vnd.oci.image.manifest.v1+json",
    config: {
      mediaType: "application/vnd.oci.image.config.v1+json",
      digest: config.digest,
      size: config.bytes.length,
    },
    layers: [{
      mediaType: "application/vnd.oci.image.layer.v1.tar+gzip",
      digest: layer.digest,
      size: layer.bytes.length,
    }],
  })));
  return { manifest, config, layer };
}

const LAYOUT = "/srv/oci";

/**
 * The rootfs-free image both hosts boot: skopeo and its installed policy
 * files where the package puts them, and an OCI layout of the probe image.
 */
export async function createSkopeoImage(probe: ProbeImage): Promise<Uint8Array> {
  const skopeo = resolveBinary("programs/skopeo/skopeo.wasm");
  const policy = resolveBinary("programs/skopeo/containers/policy.json");
  const registriesD = dirname(
    resolveBinary("programs/skopeo/containers/registries.d/default.yaml"),
  );
  const fs = KandeloImageFs.create();
  try {
    // ensureDirRecursive creates the missing parents of the path it is given.
    fs.ensureDirRecursive(SKOPEO_PATH);
    fs.ensureDirRecursive("/etc/containers/registries.d/default.yaml");
    fs.mkdir("/tmp", 0o1777);
    // The host puts the certificate of the browser's HTTPS bridge here, but
    // only in an image that has the directory, as one with ca-certificates.
    fs.ensureDirRecursive("/etc/ssl/certs/ca-certificates.crt");
    fs.createFileWithOwner(SKOPEO_PATH, 0o755, 0, 0, new Uint8Array(readFileSync(skopeo)));
    fs.writeFile("/etc/containers/policy.json", new Uint8Array(readFileSync(policy)));
    fs.writeFile(
      "/etc/containers/registries.d/default.yaml",
      new Uint8Array(readFileSync(`${registriesD}/default.yaml`)),
    );
    fs.ensureDirRecursive(`${LAYOUT}/blobs/sha256/${probe.manifest.hex}`);
    for (const { hex, bytes } of [probe.manifest, probe.config, probe.layer]) {
      fs.writeFile(`${LAYOUT}/blobs/sha256/${hex}`, bytes);
    }
    fs.writeFile(`${LAYOUT}/oci-layout`, Buffer.from(JSON.stringify({ imageLayoutVersion: "1.0.0" })));
    fs.writeFile(`${LAYOUT}/index.json`, Buffer.from(JSON.stringify({
      schemaVersion: 2,
      manifests: [{
        mediaType: "application/vnd.oci.image.manifest.v1+json",
        digest: probe.manifest.digest,
        size: probe.manifest.bytes.length,
        annotations: { "org.opencontainers.image.ref.name": "probe" },
      }],
    })));
    return await fs.saveImage();
  } finally {
    fs.reset();
  }
}

export interface StepResult {
  argv: string[];
  status: number;
  stdout: string;
  stderr: string;
}

/** Commands on the local layout; none needs a network. */
export const LOCAL_STEPS: string[][] = [
  ["skopeo", "--version"],
  ["skopeo", "inspect", "--raw", `oci:${LAYOUT}:probe`],
  ["skopeo", "inspect", `oci:${LAYOUT}:probe`],
  ["skopeo", "copy", "--quiet", "--preserve-digests", `oci:${LAYOUT}:probe`, "dir:/tmp/copy"],
  ["skopeo", "inspect", "--raw", "dir:/tmp/copy"],
];

/** Files the copy must have written, read back from the guest. */
export function copiedFiles(probe: ProbeImage): string[] {
  return ["manifest.json", probe.config.hex, probe.layer.hex]
    .map((name) => `/tmp/copy/${name}`);
}

function stepProblems(step: StepResult): string[] {
  return step.status === 0 && step.stderr === ""
    ? []
    : [`${step.argv.join(" ")}: status ${step.status}, stderr ${JSON.stringify(step.stderr)}`];
}

/** Every way the local results differ from what skopeo must produce. */
export function localProblems(
  probe: ProbeImage,
  steps: StepResult[],
  files: Record<string, Uint8Array | null>,
): string[] {
  const problems = steps.flatMap(stepProblems);
  const manifest = Buffer.from(probe.manifest.bytes).toString();
  const [version, raw, inspected, copy, copiedRaw] = steps.map((step) => step.stdout);
  if (version !== "skopeo version 1.25.2\n") problems.push(`--version printed ${JSON.stringify(version)}`);
  if (raw !== manifest) problems.push(`inspect --raw printed ${JSON.stringify(raw)}`);
  try {
    const summary = JSON.parse(inspected ?? "");
    if (summary.Digest !== probe.manifest.digest) problems.push(`inspect Digest ${summary.Digest}`);
    if (JSON.stringify(summary.Layers) !== JSON.stringify([probe.layer.digest])) {
      problems.push(`inspect Layers ${JSON.stringify(summary.Layers)}`);
    }
    if (summary.Architecture !== "wasm32" || summary.Os !== "kandelo") {
      problems.push(`inspect platform ${summary.Os}/${summary.Architecture}`);
    }
  } catch {
    problems.push(`inspect printed ${JSON.stringify(inspected)}`);
  }
  if (copy !== "") problems.push(`copy --quiet printed ${JSON.stringify(copy)}`);
  if (copiedRaw !== manifest) problems.push(`inspect --raw of the copy printed ${JSON.stringify(copiedRaw)}`);
  const expected: Record<string, Blob> = {
    "manifest.json": probe.manifest,
    [probe.config.hex]: probe.config,
    [probe.layer.hex]: probe.layer,
  };
  for (const [path, bytes] of Object.entries(files)) {
    const want = expected[path.slice("/tmp/copy/".length)];
    if (bytes === null || sha256(bytes) !== want.hex) problems.push(`${path} differs from ${want.digest}`);
  }
  return problems;
}

/** The registry host the browser test's fixture answers for. */
export const REGISTRY = "registry.test";
const REPOSITORY = `${REGISTRY}/kandelo/probe`;

/** Commands that pull the probe image from an anonymous registry. */
export const REGISTRY_STEPS: string[][] = [
  ["skopeo", "inspect", "--raw", `docker://${REPOSITORY}:latest`],
  ["skopeo", "copy", "--quiet", `docker://${REPOSITORY}:latest`, "oci:/tmp/pulled:probe"],
  ["skopeo", "inspect", "--raw", "oci:/tmp/pulled:probe"],
];

export function registryProblems(probe: ProbeImage, steps: StepResult[]): string[] {
  const problems = steps.flatMap(stepProblems);
  const manifest = Buffer.from(probe.manifest.bytes).toString();
  const [raw, copy, pulledRaw] = steps.map((step) => step.stdout);
  if (raw !== manifest) problems.push(`registry inspect --raw printed ${JSON.stringify(raw)}`);
  if (copy !== "") problems.push(`registry copy --quiet printed ${JSON.stringify(copy)}`);
  if (pulledRaw !== manifest) problems.push(`inspect --raw of the pull printed ${JSON.stringify(pulledRaw)}`);
  return problems;
}

export interface RegistryResponse {
  status: number;
  contentType: string;
  body: Uint8Array;
}

/**
 * An anonymous distribution-spec registry holding the probe image as
 * kandelo/probe:latest. It asks for no token, so no Authorization header
 * is needed.
 */
export function registryResponse(probe: ProbeImage, target: URL): RegistryResponse {
  const json = (status: number, value: unknown): RegistryResponse => ({
    status, contentType: "application/json", body: Buffer.from(JSON.stringify(value)),
  });
  if (target.host !== REGISTRY) return json(404, { errors: [{ code: "NAME_UNKNOWN" }] });
  const path = target.pathname;
  if (path === "/v2/") return json(200, {});
  const manifests = "/v2/kandelo/probe/manifests/";
  if (path === `${manifests}latest` || path === `${manifests}${probe.manifest.digest}`) {
    return {
      status: 200,
      contentType: "application/vnd.oci.image.manifest.v1+json",
      body: probe.manifest.bytes,
    };
  }
  for (const item of [probe.config, probe.layer]) {
    if (path === `/v2/kandelo/probe/blobs/${item.digest}`) {
      return { status: 200, contentType: "application/octet-stream", body: item.bytes };
    }
  }
  return json(404, { errors: [{ code: "MANIFEST_UNKNOWN" }] });
}
