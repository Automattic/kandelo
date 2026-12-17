#!/usr/bin/env node
// mkrootfs — build kandelo rootfs VFS images.
//
// Usage:
//   mkrootfs build <manifest> <sourceTree> -o <output.kandelo-disk> [--compress] [options]
//
// Inspect, extract and patch images with `cargo xtask vfs-image describe`,
// `extract` and `add`.

const USAGE = `Usage: mkrootfs build <manifest> <sourceTree> -o <output.kandelo-disk> [--compress] [options]
Inspect, extract and patch images with cargo xtask vfs-image describe|extract|add.
`;

process.stdout.on("error", (error: NodeJS.ErrnoException) => {
  if (error.code === "EPIPE") {
    process.exitCode = 0;
    return;
  }
  throw error;
});

async function main(argv: string[]): Promise<number> {
  const cmd = argv[2];
  if (!cmd || cmd === "--help" || cmd === "-h") {
    process.stdout.write(USAGE);
    return 0;
  }
  switch (cmd) {
    case "build": {
      const { runBuild } = await import("./cli/build.ts");
      return await runBuild(argv.slice(3));
    }
    default:
      process.stderr.write(`mkrootfs: unknown command "${cmd}"\n`);
      process.stderr.write(USAGE);
      return 2;
  }
}

main(process.argv).then((code) => {
  process.exitCode = code;
});
