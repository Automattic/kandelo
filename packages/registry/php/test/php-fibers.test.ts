import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { EXTENSION_REQUEST_STACK_FAULT_V1 } from "../../../../host/src/generated/abi";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { NodePlatformIO } from "../../../../host/src/vfs/host-directories";
import { ensureDirRecursive, writeVfsFile } from "../../../../images/vfs/lib/image-helpers";
import {
  makeHostScratchTempRoot,
  runCentralizedProgram,
  type RunProgramOptions,
} from "../../../../host/test/centralized-test-helper";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";

const phpPath = tryResolveBinary("programs/php/php.wasm");
const phpFpmPath = tryResolveBinary("programs/php/php-fpm.wasm");
const curlSoPath = tryResolveBinary("programs/php/curl.so");

/** Runs PHP source text, without `<?php`, in the command-line PHP. */
function runPhp(
  source: string,
  args: string[] = [],
  options: Partial<RunProgramOptions> = { io: new NodePlatformIO() },
) {
  return runCentralizedProgram({
    programPath: phpPath!,
    argv: ["php", "-n", "-d", "display_errors=stderr", "-d", "log_errors=0", ...args, "-r", source],
    timeout: 120_000,
    ...options,
  });
}

// Zend's fibers run on the SDK's guest-local continuations
// (patches/0007-run-fibers-on-kandelo-continuations.patch).
describe.skipIf(!phpPath)("PHP fibers on Kandelo", () => {
  it("passes values, nests, and suspends below PHP's own C functions", async () => {
    const { stdout, stderr, exitCode } = await runPhp(`
      $counter = new Fiber(function (int $n) {
          while (true) $n = Fiber::suspend($n * 2);
      });
      echo $counter->start(1), $counter->resume(2), $counter->resume(3), "\\n";

      $outer = new Fiber(function () {
          $inner = new Fiber(function () {
              Fiber::suspend("inner");
              return "returned";
          });
          Fiber::suspend($inner->start());
          $inner->resume();
          Fiber::suspend($inner->getReturn());
      });
      echo $outer->start(), " ", $outer->resume(), "\\n";
      $outer->resume();
      var_dump($outer->isTerminated());

      // array_map, usort and preg_replace_callback are C functions with the
      // fiber suspended below them.
      $mapped = new Fiber(fn () => array_map(fn ($x) => Fiber::suspend($x) + $x, [1, 2, 3]));
      $value = $mapped->start();
      while (!$mapped->isTerminated()) $value = $mapped->resume($value * 10);
      echo json_encode($mapped->getReturn()), "\\n";

      $sorted = new Fiber(function () {
          $values = [3, 1, 2];
          usort($values, function ($a, $b) { Fiber::suspend(); return $a <=> $b; });
          return $values;
      });
      for ($sorted->start(); !$sorted->isTerminated(); $sorted->resume());
      echo json_encode($sorted->getReturn()), "\\n";

      $replaced = new Fiber(fn () =>
          preg_replace_callback("/[a-z]/", fn ($m) => Fiber::suspend($m[0]), "a-b"));
      $value = $replaced->start();
      while (!$replaced->isTerminated()) $value = $replaced->resume(strtoupper($value));
      echo $replaced->getReturn(), "\\n";
    `);
    expect(stderr).toBe("");
    expect(stdout).toBe([
      "246", "inner returned", "bool(true)", "[11,22,33]", "[1,2,3]", "A-B", "",
    ].join("\n"));
    expect(exitCode).toBe(0);
  }, 240_000);

  it("throws across switches and unwinds a fiber that never finishes", async () => {
    const { stdout, stderr, exitCode } = await runPhp(`
      try {
          (new Fiber(fn () => throw new LogicException("out")))->start();
      } catch (LogicException $e) { echo "caught ", $e->getMessage(), "\\n"; }

      $fiber = new Fiber(function () {
          try { Fiber::suspend(); }
          catch (LogicException $e) { return "inside " . $e->getMessage(); }
      });
      $fiber->start();
      $fiber->throw(new LogicException("in"));
      echo $fiber->getReturn(), "\\n";

      $dropped = new Fiber(function () {
          try { Fiber::suspend(); } finally { echo "finally\\n"; }
      });
      $dropped->start();
      unset($dropped);
      gc_collect_cycles();
      echo "after\\n";

      $fibers = [];
      for ($i = 0; $i < 50; $i++) {
          $fibers[$i] = new Fiber(function () use ($i) {
              $held = array_map(fn ($j) => "fiber-$i-$j", range(0, 199));
              Fiber::suspend();
              return count(array_filter($held, fn ($s) => str_starts_with($s, "fiber-$i-")));
          });
          $fibers[$i]->start();
      }
      $sum = 0;
      foreach (array_reverse($fibers) as $f) { $f->resume(); $sum += $f->getReturn(); }
      echo $sum, "\\n";

      register_shutdown_function(function () { echo "shutdown\\n"; });
      (new Fiber(function () { echo "exiting\\n"; exit(7); }))->start();
      echo "not reached\\n";
    `);
    expect(stderr).toBe("");
    expect(stdout).toBe([
      "caught out", "inside in", "finally", "after", "10000", "exiting", "shutdown", "",
    ].join("\n"));
    expect(exitCode).toBe(7);
  }, 240_000);

  it("forks inside a fiber and resumes it in both processes", async () => {
    const { stdout, stderr, exitCode } = await runPhp(`
      $fiber = new Fiber(function () {
          $pid = pcntl_fork();
          Fiber::suspend($pid);
          return "done";
      });
      $pid = $fiber->start();
      $fiber->resume();
      if ($pid === 0) exit($fiber->getReturn() === "done" ? 3 : 4);
      pcntl_waitpid($pid, $status);
      echo pcntl_wexitstatus($status), " ", $fiber->getReturn(), "\\n";
    `);
    expect(stderr).toBe("");
    expect(stdout).toBe("3 done\n");
    expect(exitCode).toBe(0);
  }, 240_000);

  // A fiber stack has no guard page here: Kandelo cannot protect pages. Zend
  // computes its own limit from the fiber's stack and checks it first.
  it("stops endless recursion in a fiber with an Error", async () => {
    const { stdout, exitCode, stderr } = await runPhp(`
      function recurse($n) { return array_map("recurse", [$n + 1]); }
      try { (new Fiber(fn () => recurse(0)))->start(); }
      catch (Error $e) { echo get_class($e), ": ", $e->getMessage(), "\\n"; }
      (new Fiber(function () { echo "next\\n"; }))->start();
    `);
    expect(stderr).toBe("");
    expect(stdout).toMatch(/^Error: Maximum call stack size of \d+ bytes[^\n]* reached[^\n]*\nnext\n$/);
    expect(exitCode).toBe(0);
  }, 240_000);

  // print_r() recurses in C without checking Zend's limit, so the SDK's
  // stack guard has to stop it, at the end of the fiber's stack and not of the
  // much larger main stack.
  //
  // SIGSEGV alone does not show that the guard did: a stray write below the
  // stack, or an overflow handler that recurses until the engine's own call
  // stack runs out, ends in SIGSEGV too. Only the guard's handler makes the
  // stack-fault request, with the stack pointer it refused, so the syscall
  // trace has to show one, for an address just below the fiber's stack.
  it("stops C recursion that overflows a fiber's stack with SIGSEGV", async () => {
    const stackSize = 128 * 1024;
    // The overflow happens in a child because the trace is complete only when
    // the program itself exits, which a program killed by a signal never does.
    const { stdout, stderr, exitCode, syscallTrace } = await runPhp(`
      $value = [];
      for ($i = 0; $i < 3000; $i++) $value = [$value];
      $print = function () use ($value) { echo strlen(print_r($value, true)) > 3000 ? "printed\\n" : "short\\n"; };
      $print();
      $pid = pcntl_fork();
      if ($pid === 0) {
          $before = file("/proc/self/maps");
          (new Fiber(function () use ($print, $before) {
              // The mapping of this fiber's stack is new.
              echo implode(array_diff(file("/proc/self/maps"), $before));
              $print();
          }))->start();
          exit(0);
      }
      pcntl_waitpid($pid, $status);
      echo pcntl_wifsignaled($status) ? "signal " . pcntl_wtermsig($status) : "not killed", "\\n";
    `, ["-d", `fiber.stack_size=${stackSize}`], { captureSyscallTrace: true });
    expect(stderr).toBe("");
    expect(stdout).toMatch(/^printed\n(?:[0-9a-f]+-[0-9a-f]+ [^\n]*\n)+signal 11\n$/);
    expect(exitCode).toBe(0);

    const stacks = [...stdout.matchAll(/^([0-9a-f]+)-([0-9a-f]+) /gm)]
      .map(([, start, end]) => ({ start: parseInt(start, 16), end: parseInt(end, 16) }))
      .filter(({ start, end }) => end - start === stackSize);
    expect(stacks, stdout).toHaveLength(1);
    const refused = syscallTrace!
      .filter(({ nr }) => nr === EXTENSION_REQUEST_STACK_FAULT_V1)
      .map(({ args }) => Number(args[0]));
    expect(refused, "stack-fault requests").toHaveLength(1);
    // print_r's frames are far smaller than 4 KiB.
    expect(refused[0]).toBeLessThan(stacks[0].start);
    expect(refused[0]).toBeGreaterThan(stacks[0].start - 4096);
  }, 240_000);

  describe.skipIf(!curlSoPath)("inside a loaded extension", () => {
    let scratch: string;
    beforeAll(() => { scratch = makeHostScratchTempRoot("kandelo-php-fibers-"); });
    afterAll(() => rmSync(scratch, { recursive: true, force: true }));

    // libcurl, linked into curl.so, calls the write callback: the frames of a
    // shared library are on the fiber's stack while it is suspended.
    it("suspends in a callback that curl.so called", async () => {
      const fixture = join(scratch, "fixture.txt");
      writeFileSync(fixture, "from-libcurl\n");
      const { stdout, stderr, exitCode } = await runPhp(`
        $transfer = new Fiber(function (string $url) {
            $ch = curl_init($url);
            $got = "";
            curl_setopt($ch, CURLOPT_WRITEFUNCTION, function ($ch, $bytes) use (&$got) {
                $got .= Fiber::suspend(strlen($bytes)) . $bytes;
                return strlen($bytes);
            });
            $ok = curl_exec($ch);
            return var_export($ok, true) . " " . $got;
        });
        echo $transfer->start(${JSON.stringify(pathToFileURL(fixture).href)}), "\\n";
        (new Fiber(function () { echo "another fiber\\n"; }))->start();
        $transfer->resume("resumed ");
        echo $transfer->getReturn();
      `, ["-d", `extension=${curlSoPath}`]);
      expect(stderr).toBe("");
      expect(stdout).toBe("13\nanother fiber\ntrue resumed from-libcurl\n");
      expect(exitCode).toBe(0);
    }, 240_000);
  });

  it.skipIf(!phpFpmPath)("runs fibers in PHP-FPM workers, request after request", async () => {
    const fs = KandeloImageFs.create();
    for (const dir of ["/etc", "/srv/www"]) ensureDirRecursive(fs, dir);
    writeVfsFile(fs, "/srv/www/fiber.php", `<?php
      $tasks = array_map(fn ($name) => new Fiber(function () use ($name) {
          foreach ([1, 2] as $step) { echo $name, $step, " "; Fiber::suspend(); }
      }), ["a", "b"]);
      foreach ($tasks as $t) $t->start();
      while ($tasks = array_filter($tasks, fn ($t) => !$t->isTerminated()))
          foreach ($tasks as $t) $t->resume();
      echo PHP_SAPI, " ", getmypid();
    `);
    writeVfsFile(fs, "/etc/fpm.conf", `[global]
daemonize = no
error_log = /tmp/fpm.log
[www]
listen = /tmp/fpm.sock
pm = static
pm.max_children = 1
catch_workers_output = yes
`);
    const chunks: Buffer[] = [];
    const errors: Buffer[] = [];
    const owner = { uid: 65534, gid: 65534 };
    const read = (path: string) => new Uint8Array(readFileSync(path)).buffer;
    const host = new NodeComputer({
      maxWorkers: 8,
      onStdout: (_pid, bytes) => chunks.push(Buffer.from(bytes)),
      onStderr: (_pid, bytes) => errors.push(Buffer.from(bytes)),
    });
    try {
      await host.start({ from: await fs.saveImage(), kernel: read(tryResolveBinary("kernel.wasm")!) });
      void host.spawn(read(phpFpmPath!), ["/usr/sbin/php-fpm", "-F", "-y", "/etc/fpm.conf"],
        { ...owner, cwd: "/tmp", env: ["HOME=/tmp", "TMPDIR=/tmp"] }).then(({ exit }) => exit);
      // A FastCGI client for three requests, one connection each.
      const exitCode = await (await host.spawn(read(phpPath!), ["php", "-n", "-r", `
        $frame = fn ($type, $body = "") => pack("CCnnCC", 1, $type, 1, strlen($body), 0, 0) . $body;
        $params = "";
        foreach (["SCRIPT_FILENAME" => "/srv/www/fiber.php", "REQUEST_METHOD" => "GET"] as $k => $v)
            $params .= chr(strlen($k)) . chr(strlen($v)) . $k . $v;
        for ($i = 0; $i < 3; $i++) {
            for ($try = 0; $try < 240; $try++) {
                if ($s = @stream_socket_client("unix:///tmp/fpm.sock", $no, $message, 1)) break;
                usleep(250000);
            }
            if (!$s) { fwrite(STDERR, $message); exit(1); }
            fwrite($s, $frame(1, pack("nCx5", 1, 0)) . $frame(4, $params) . $frame(4) . $frame(5));
            $reply = stream_get_contents($s);
            for ($at = 0, $out = ""; $at < strlen($reply); $at += 8 + $h["length"] + $h["pad"]) {
                $h = unpack("Cversion/Ctype/nid/nlength/Cpad", $reply, $at);
                if ($h["type"] === 6) $out .= substr($reply, $at + 8, $h["length"]);
            }
            echo explode("\\r\\n\\r\\n", $out, 2)[1], "\\n";
        }
      `], { ...owner, env: ["HOME=/tmp"] })).exit;
      expect(Buffer.concat(errors).toString()).toBe("");
      expect(exitCode).toBe(0);
    } finally {
      await host.destroy();
    }
    const lines = Buffer.concat(chunks).toString().trimEnd().split("\n");
    expect(lines).toHaveLength(3);
    // One worker serves every request.
    expect(new Set(lines).size).toBe(1);
    expect(lines[0]).toMatch(/^a1 b1 a2 b2 fpm-fcgi \d+$/);
  }, 240_000);
});
