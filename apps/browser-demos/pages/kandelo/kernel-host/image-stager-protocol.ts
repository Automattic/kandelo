import type { OpfsFileReference } from "../../../../../host/src/vfs/opfs-file-reference";

export type ImageStagerRequest =
  | { type: "stage"; file: OpfsFileReference; moduleBytes: Uint8Array; maximumLength: number }
  | { type: "input"; bytes: Uint8Array | null }
  | { type: "cancel"; message: string };

export type ImageStagerResponse =
  | { type: "input-needed" }
  | { type: "staged"; length: number; imageSha256: string; closed: true }
  | { type: "error"; message: string; errno?: number; closed: boolean };
