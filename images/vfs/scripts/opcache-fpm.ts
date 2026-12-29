import type { NodeKernelHost } from "../../../host/src/node-kernel-host";

const configPath = "/tmp/kandelo-opcache-fpm.conf";
const socketPath = "/tmp/kandelo-opcache-fpm.sock";
const compilerPath = "/tmp/kandelo-opcache-compile.php";
const blacklistPath = "/tmp/kandelo-opcache-blacklist";
const logPath = "/tmp/kandelo-opcache-fpm.log";
const complete = "===OPCACHE_COMPILE_COMPLETE===";

export const opcacheCompileScript = String.raw`
$cli = PHP_SAPI === 'cli';
if (!extension_loaded('Zend OPcache')) {
    if ($cli) { fwrite(STDERR, "[prewarm] Zend OPcache is not loaded\n"); exit(1); }
    http_response_code(500);
    exit('Zend OPcache is not loaded');
}
$input = file_get_contents($cli ? 'php://stdin' : 'php://input');
$files = preg_split('/\r?\n/', $input, -1, PREG_SPLIT_NO_EMPTY);
$compiled = 0;
foreach ($files as $entry) {
    $path = base64_decode($entry, true);
    if ($path !== false && @opcache_compile_file($path)) $compiled++;
}
$summary = 'compiled=' . $compiled . ' failed=' . (count($files) - $compiled);
if ($cli) { fwrite(STDERR, '[prewarm] ' . $summary . "\n"); }
else { echo '${complete}', "\n", $summary, "\n"; }
`;

export function encodeOpcachePaths(files: string[]): Uint8Array {
  return new TextEncoder().encode(`${files.map(path => Buffer.from(path, "utf8").toString("base64")).join("\n")}\n`);
}

// Use the existing guest PHP CLI as the transport to the build-only Unix
// socket. Request construction and reply validation stay in the host.
const client = String.raw`
$socket = false;
for ($i = 0; $i < 240; $i++) {
    $socket = @stream_socket_client('unix://${socketPath}', $errno, $message, 1);
    if ($socket !== false) break;
    usleep(250000);
}
if (!$socket) { fwrite(STDERR, "$errno $message\n"); exit(1); }
stream_set_timeout($socket, 600);
$bytes = stream_get_contents(STDIN);
while ($bytes !== '') {
    $written = fwrite($socket, $bytes);
    if (!$written) exit(1);
    $bytes = substr($bytes, $written);
}
fpassthru($socket);
if (stream_get_meta_data($socket)['timed_out']) exit(1);
`;

const FCGI_MAX_RECORD_BYTES = 65_535;

function frame(type: number, content: Uint8Array = new Uint8Array()): Buffer {
  const header = Buffer.alloc(8);
  header[0] = 1;
  header[1] = type;
  header.writeUInt16BE(1, 2);
  header.writeUInt16BE(content.byteLength, 4);
  return Buffer.concat([header, content]);
}

function compileRequest(input: Uint8Array): Uint8Array {
  const settings = {
    SCRIPT_FILENAME: compilerPath,
    SCRIPT_NAME: compilerPath,
    REQUEST_METHOD: "POST",
    SERVER_PROTOCOL: "HTTP/1.1",
    CONTENT_TYPE: "application/octet-stream",
    CONTENT_LENGTH: String(input.byteLength),
  };
  // All the parameter names and values here are fixed ASCII or a decimal
  // length, so their FastCGI length encodings each fit in one byte.
  const parameters = Buffer.concat(Object.entries(settings).map(([name, value]) =>
    Buffer.concat([Buffer.from([name.length, value.length]), Buffer.from(`${name}${value}`)])));
  const frames = [frame(1, Uint8Array.of(0, 1, 0, 0, 0, 0, 0, 0)), frame(4, parameters), frame(4)];
  for (let offset = 0; offset < input.byteLength; offset += FCGI_MAX_RECORD_BYTES) {
    frames.push(frame(5, input.subarray(offset, offset + FCGI_MAX_RECORD_BYTES)));
  }
  frames.push(frame(5));
  return Buffer.concat(frames);
}

function requireCompiled(response: Uint8Array): number {
  const wire = Buffer.from(response.buffer, response.byteOffset, response.byteLength);
  const stdout: Buffer[] = [];
  const stderr: Buffer[] = [];
  let applicationExit: number | undefined;
  let at = 0;
  for (; at + 8 <= wire.length;) {
    const type = wire[at + 1];
    const length = wire.readUInt16BE(at + 4);
    const start = at + 8;
    const next = start + length + wire[at + 6];
    if (wire[at] !== 1 || wire.readUInt16BE(at + 2) !== 1 || next > wire.length) {
      throw new Error("Invalid PHP-FPM cache compilation response");
    }
    const bytes = wire.subarray(start, start + length);
    if (type === 6) stdout.push(bytes);
    if (type === 7) stderr.push(bytes);
    if (type === 3 && length === 8 && bytes[4] === 0) applicationExit = bytes.readUInt32BE(0);
    at = next;
  }
  const output = Buffer.concat(stdout).toString();
  const boundary = output.indexOf("\r\n\r\n");
  const body = boundary < 0 ? "" : output.slice(boundary + 4);
  const summary = body.startsWith(`${complete}\n`)
    ? /^compiled=(\d+) failed=(\d+)$/.exec(body.slice(complete.length).trim())
    : null;
  if (at !== wire.length || applicationExit !== 0 || !summary || /^Status: [45]\d\d/m.test(output.slice(0, boundary))) {
    throw new Error(`PHP-FPM cache compilation failed: ${Buffer.concat(stderr).toString() || output}`);
  }
  console.log(`[opcache-prewarm] ${summary[0]}`);
  return Number(summary[1]);
}

export async function startOpcacheCompiler(
  host: NodeKernelHost,
  fpm: ArrayBuffer,
  iniArgs: readonly string[],
  owner: { uid: number; gid: number },
  runCli: (phase: string, args: string[], stdin?: Uint8Array) => Promise<Uint8Array>,
): Promise<(phase: string, files: string[]) => Promise<number>> {
  const encode = (content: string) => new TextEncoder().encode(content);
  await host.writeFileToVfs(compilerPath, encode(`<?php${opcacheCompileScript}`), 0o644);
  await host.writeFileToVfs(blacklistPath, encode(`${compilerPath}\n`), 0o644);
  await host.writeFileToVfs(configPath, encode(`[global]
daemonize = no
error_log = ${logPath}
[www]
listen = ${socketPath}
pm = static
pm.max_children = 1
catch_workers_output = yes
`), 0o644);

  // Zend's file-cache identity includes functions registered by the SAPI.
  // Generate cache files in the same PHP-FPM executable that serves them.
  const exit = host.spawn(fpm, ["/usr/sbin/php-fpm", "-F", "-y", configPath, ...iniArgs,
    "-d", `opcache.blacklist_filename=${blacklistPath}`, "-d", "max_execution_time=0"],
  { ...owner, cwd: "/tmp", env: ["HOME=/tmp", "TMPDIR=/tmp"] }).then(({ exit }) => exit);
  return async (phase, files) => {
    const response = await Promise.race([
      runCli(phase, ["-n", "-r", client], compileRequest(encodeOpcachePaths(files))),
      exit.then(async code => {
        const log = await host.readFileFromVfs(logPath);
        throw new Error(`PHP-FPM exited with code ${code}${log ? `: ${new TextDecoder().decode(log)}` : ""}`);
      }),
    ]);
    return requireCompiled(response);
  };
}
