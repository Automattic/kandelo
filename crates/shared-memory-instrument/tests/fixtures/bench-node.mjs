import { readFile } from 'node:fs/promises';
import { parentPort, workerData } from 'node:worker_threads';
import { bench } from './bench-runner.mjs';
// The micro-benchmark stays in a disposable Worker and returns scalars.
const { ordinary, grouped, options } = workerData;
parentPort.postMessage(await bench(await readFile(ordinary), await readFile(grouped), options));
