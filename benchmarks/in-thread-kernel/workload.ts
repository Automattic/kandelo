// Whole-workload benchmarks for the in-thread kernel, timed inside the guest
// so host boot is excluded. The kernel comes from the binary resolver (the
// active SourceOnly projection, or WASM_POSIX_SOURCE_ONLY_BINARY_ROOT), so a
// baseline and a direct projection compare the same way the conformance
// suites do.
//
// Usage: [IMAGE=<rootfs.kandelo-disk>] npx tsx benchmarks/in-thread-kernel/workload.ts <configure|ruby|shell> [reps]
//   configure  generated autoconf configure from configure-fixture/ (run inside /tmp)
//   ruby       ruby -e 'exit' process start plus interpreter boot, and require "json"
//   shell      a loop of small shell builtins and coreutils execs
import { readFileSync, readdirSync, statSync } from "fs";
import { join, relative, resolve } from "path";
import { NodeKernelHost } from "../../host/src/node-kernel-host";

const workload = process.argv[2] ?? "configure";
const reps = Number(process.argv[3] ?? 5);
const OUT = ".scratch/in-thread-kernel";

function shar(root: string): string {
  // A shell archive: one quoted heredoc per file, so the guest shell can
  // unpack the fixture with no extra tools.
  const files: string[] = [];
  const walk = (dir: string): void => {
    for (const name of readdirSync(dir)) {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) walk(path);
      else files.push(path);
    }
  };
  walk(root);
  let script = "";
  for (const path of files) {
    const rel = relative(root, path);
    const text = readFileSync(path, "utf8");
    if (text.includes("KBENCH_SHAR_EOF")) throw new Error(`${rel} contains the heredoc marker`);
    script += `mkdir -p "$(dirname '${rel}')"\ncat > '${rel}' <<'KBENCH_SHAR_EOF'\n${text}${text.endsWith("\n") ? "" : "\n"}KBENCH_SHAR_EOF\n`;
  }
  return script;
}

// Every script prints `<metric>_ms=<n>` lines; one per repetition.
const now = 'kb_now() { date +%s%N; }';
const scripts: Record<string, () => string> = {
  configure: () => `set -e
${now}
mkdir -p /tmp/kbench && cd /tmp/kbench
${shar(resolve(OUT, "configure-fixture"))}
chmod +x configure
i=0
while [ $i -lt ${reps} ]; do
  rm -f config.status config.log Makefile sub/*.mk
  s=$(kb_now)
  if [ -n "\${KBENCH_TRACE:-}" ]; then sh -x ./configure; else
  sh ./configure > configure.out 2>&1 || { cat configure.out config.log; exit 1; }; fi
  e=$(kb_now)
  echo configure_ms=$(( (e - s) / 1000000 ))
  i=$((i + 1))
done
grep -q 'kbench 1.0' Makefile || { echo "configure produced no Makefile"; exit 1; }
`,
  ruby: () => `set -e
${now}
i=0
while [ $i -lt ${reps} ]; do
  s=$(kb_now); ruby -e 'exit 0'; e=$(kb_now)
  echo ruby_start_ms=$(( (e - s) / 1000000 ))
  s=$(kb_now); ruby -e 'require "json"; JSON.generate({a: 1}) == %q({"a":1}) or exit 1'; e=$(kb_now)
  echo ruby_json_ms=$(( (e - s) / 1000000 ))
  i=$((i + 1))
done
`,
  shell: () => `set -e
${now}
i=0
while [ $i -lt ${reps} ]; do
  s=$(kb_now)
  j=0
  while [ $j -lt 50 ]; do
    test -d /tmp && test -f /etc/passwd && cat /etc/passwd > /dev/null && ls / > /dev/null
    j=$((j + 1))
  done
  e=$(kb_now)
  echo shell_loop_ms=$(( (e - s) / 1000000 ))
  i=$((i + 1))
done
`,
};

const script = scripts[workload];
if (!script) throw new Error(`unknown workload ${workload}`);
const image = process.env.IMAGE ? new Uint8Array(readFileSync(resolve(process.env.IMAGE))) : ("default" as const);
let stdout = "";
const host = new NodeKernelHost({
  maxWorkers: 32,
  rootfsImage: image,
  // KBENCH_STREAM=1 streams guest output (for diagnosing a stalled run).
  onStdout: (_pid, data) => {
    if (process.env.KBENCH_STREAM === "1") process.stdout.write(data);
    else stdout += new TextDecoder().decode(data);
  },
  onStderr: (_pid, data) => process.stderr.write(data),
});
await host.init();
let status = 1;
try {
  const { exit } = await host.spawnFromVfs("/bin/sh", ["sh", "-s"], {
    env: ["PATH=/usr/local/bin:/usr/bin:/bin", "HOME=/tmp", "LANG=C",
      ...(process.env.KBENCH_TRACE ? ["KBENCH_TRACE=1"] : [])],
    stdin: new TextEncoder().encode(script()),
  });
  status = await Promise.race([
    exit,
    new Promise<number>((_, reject) => setTimeout(() => reject(new Error("workload timed out")),
      Number(process.env.TIMEOUT ?? 1_800_000))),
  ]);
} finally {
  await host.destroy().catch(() => {});
}
process.stdout.write(stdout);
process.exit(status);
