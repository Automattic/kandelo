import type { OwnedJobRead } from "../../src/kernel/owned-jobs";

/** Drain the real owned process family before inspecting its result. */
export async function readGuestJob(host: {
  readOwnedJob(id: string, offset?: number, limit?: number): Promise<OwnedJobRead>;
  releaseOwnedJob(id: string): Promise<void>;
}, id: string, timeoutMs = 330_000, { allowTruncatedOutput = false } = {}) {
  let cursor: number | undefined = 0;
  let stdout = "", stderr = "", outputTruncated = false;
  const decoders = { stdout: new TextDecoder(), stderr: new TextDecoder() };
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const result = await host.readOwnedJob(id, cursor, 65536);
    if (result.expired) {
      if (!allowTruncatedOutput) throw new Error(`Guest job output expired: ${id}`);
      cursor = undefined;
      stdout = stderr = "";
      decoders.stdout = new TextDecoder();
      decoders.stderr = new TextDecoder();
      outputTruncated = true;
      continue;
    }
    for (const chunk of result.chunks) {
      const text = decoders[chunk.stream].decode(chunk.bytes, { stream: true });
      if (chunk.stream === "stdout") stdout += text;
      else stderr += text;
    }
    cursor = result.next;
    if (result.terminationObserved && !result.hasMore) {
      await host.releaseOwnedJob(id);
      return { exitCode: result.exitCode, status: result.status, outputTruncated,
        stdout: stdout + decoders.stdout.decode(), stderr: stderr + decoders.stderr.decode() };
    }
    if (Date.now() >= deadline) {
      throw new Error(`Guest job family did not retire: ${id}\n${stdout}\n${stderr}`);
    }
    if (!result.hasMore) await new Promise(resolve => setTimeout(resolve, 20));
  }
}
