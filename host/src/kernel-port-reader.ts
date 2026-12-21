// A Worker's reads from its own channel from the kernel Worker, the port the
// Worker supervisor hands it (`KernelPortMessage`): the init, then, for a
// grouped launch, the messages that complete it. Nothing reads the channel
// after the init, so the Worker closes it there.
//
// WHY JavaScript: Worker message ports, which only the JavaScript hosts have
// (Implementation Language Contract).

export interface KernelPortReader {
  /** The kernel's next message, in the order it was posted. */
  next(): Promise<unknown>;
  /** Stop reading and close the port. */
  close(): void;
}

/**
 * Read a port through `subscribe`, which delivers each message and returns
 * the function that unsubscribes and closes the port. Every message waits in
 * order until `next` takes it, so none is lost between two reads.
 */
export function readKernelPort(
  subscribe: (deliver: (value: unknown) => void) => () => void,
): KernelPortReader {
  const queued: unknown[] = [];
  const waiting: ((value: unknown) => void)[] = [];
  const close = subscribe((value) => {
    const take = waiting.shift();
    if (take === undefined) queued.push(value);
    else take(value);
  });
  return {
    next: () => queued.length > 0
      ? Promise.resolve(queued.shift())
      : new Promise((resolve) => { waiting.push(resolve); }),
    close,
  };
}
