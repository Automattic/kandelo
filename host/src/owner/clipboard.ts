/**
 * Host clipboard text → the guest's clipboard agent, through
 * `/dev/kandelo/clipboard` (crates/runtime-core/src/clipboard.rs).
 *
 * Both hosts expose `offerClipboardText(text)`. It resolves once the agent
 * has installed the text as the desktop's selection, or with the reason it
 * could not. Text is never truncated: over the cap is a failure, not a
 * shorter paste.
 */
import {
  ERRNO,
  KANDELO_CLIPBOARD_ACK_NO_AGENT,
  KANDELO_CLIPBOARD_ACK_SUPERSEDED,
  KANDELO_CLIPBOARD_MAX_TEXT_BYTES,
} from "../generated/abi.js";
import { AnswerReader, joinPieces, ComputerRequestError } from "../shared/request-record.js";

/** Why an offer did not become the guest's clipboard. */
export type ClipboardOfferFailure =
  /** No clipboard agent holds the device (or it closed it before answering). */
  | "no-agent"
  /** Over `KANDELO_CLIPBOARD_MAX_TEXT_BYTES` of UTF-8. */
  | "too-large"
  /** Not valid UTF-8 (the kernel's check). */
  | "invalid-text"
  /** The agent answered with an error; `errno` carries it. */
  | "agent-error"
  /** A newer offer replaced this one before the agent answered. */
  | "superseded"
  /** The agent did not answer within the timeout. */
  | "timeout";

export type ClipboardOfferResult =
  | { ok: true; seq: number }
  | { ok: false; reason: ClipboardOfferFailure; errno?: number };

/** How an offer ended, from the kernel's answer to it. */
export function readOfferAnswer(pieces: readonly Uint8Array[]): ClipboardOfferResult {
  const reader = new AnswerReader(joinPieces(pieces));
  const seq = reader.word();
  const status = reader.word() | 0;
  if (status === 0) return { ok: true, seq };
  if (status === KANDELO_CLIPBOARD_ACK_SUPERSEDED) return { ok: false, reason: "superseded" };
  if (status === KANDELO_CLIPBOARD_ACK_NO_AGENT) return { ok: false, reason: "no-agent" };
  if (status === -ERRNO.ETIMEDOUT) return { ok: false, reason: "timeout" };
  return { ok: false, reason: "agent-error", errno: -status };
}

/** Why the kernel did not take an offer. */
export function offerRefusal(error: unknown): ClipboardOfferResult {
  if (error instanceof ComputerRequestError) {
    if (error.errno === ERRNO.ENXIO) return { ok: false, reason: "no-agent" };
    if (error.errno === ERRNO.EMSGSIZE) return { ok: false, reason: "too-large" };
    if (error.errno === ERRNO.EINVAL) return { ok: false, reason: "invalid-text" };
  }
  throw error;
}

/** Why no selection came. */
export function selectionRefusal(error: unknown): GuestClipboardResult {
  if (error instanceof ComputerRequestError) {
    if (error.errno === ERRNO.ETIMEDOUT) return { ok: false, reason: "timeout" };
    if (error.errno === ERRNO.ENXIO) return { ok: false, reason: "no-agent" };
  }
  throw error;
}

/**
 * The bytes a host offers for clipboard `text`: CRLF pairs become LF (a
 * Windows clipboard gives CRLF, and a terminal turns each pasted LF into a
 * CR, so CRLF would arrive as two Enters per line; a lone CR is left
 * alone), then UTF-8. Returns null when the result is over the cap.
 */
export function encodeClipboardText(text: string): Uint8Array | null {
  const bytes = new TextEncoder().encode(text.replace(/\r\n/g, "\n"));
  return bytes.byteLength > KANDELO_CLIPBOARD_MAX_TEXT_BYTES ? null : bytes;
}

/** What the user of the host can do with the desktop's clipboard. */
export interface ClipboardState {
  /** A clipboard agent shares text with the desktop. */
  agent: boolean;
  /** The number of a copy that was made in the desktop and that no copy key of
   * the host asked for, as from a menu, until the host has it
   * (`guestClipboardText`) or something takes its place. Each copy has another
   * number. The text is not told. */
  copy: number | null;
}

/**
 * Copy-out: the desktop's selection after a copy gesture. `timeout` means
 * the guest reported no new selection in time (the chord copied nothing,
 * e.g. Ctrl+C in a terminal with no selection), which leaves the host
 * clipboard alone.
 */
/**
 * `no-agent`: the agent reported a selection but released the device (it
 * exited) before the host read it, and release drops the text. That is a
 * failed copy, never an empty one.
 */
export type GuestClipboardResult =
  | { ok: true; text: string }
  | { ok: false; reason: "timeout" | "no-agent" };
