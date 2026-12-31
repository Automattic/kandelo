/**
 * The engine made no Worker, or one that failed before it ran anything. An
 * adapter that asks another Worker to make it hears of this only later: its
 * handle then reports this error, and no exit.
 *
 * WHY JavaScript: the host makes its Workers. WHY a file of its own: browsers
 * use it, and shared/worker-adapter.ts imports Node.js modules.
 */
export class WorkerRefusedError extends Error {}
