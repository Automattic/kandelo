/** Tells the kernel that a host socket call has to be tried again later. */
export class EagainError extends Error {
  readonly errno = 11;
  constructor() { super("EAGAIN"); }
}
