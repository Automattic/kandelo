import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { COREUTILS_ALIASES } from "../../images/vfs/lib/init/shell-manifest-files";

// A command that is a program under another name must do what its own name
// says. Some programs look at the name they are started under (xz, bzip2,
// coreutils) and some ignore it (GNU gzip and grep), so a link that exists
// proves nothing. These cases run each name on real data and check the bytes.
const partialDir = join(findRepoRoot(), "local-binaries/partial");
const partialManifest = join(partialDir, "partial.json");
const images = [
  { name: "shell", complete: true, file: tryResolveBinary("programs/wasm32/shell.kandelo-disk") },
  {
    name: "build image", complete: false,
    file: tryResolveBinary("programs/wasm32/kandelo-build-image.kandelo-disk"),
  },
  {
    name: "partial image", complete: false,
    file: existsSync(partialManifest)
      ? join(partialDir, (JSON.parse(readFileSync(partialManifest, "utf8")) as { file: string }).file)
      : null,
  },
].filter((image): image is { name: string; complete: boolean; file: string } => image.file !== null);

const text = (value: string) => new TextEncoder().encode(value);
/** Lines, then every byte value, so a text-only path cannot pass. */
const payload = new Uint8Array([
  ...text(Array.from({ length: 1000 }, (_, i) => `${i + 1}\n`).join("")),
  ...Array.from({ length: 256 }, (_, i) => i),
]);

describe.skipIf(images.length === 0)("commands that are another name of a program", () => {
  describe.each(images)("$name", ({ file, complete }) => {
    let host: NodeComputer;
    let stdout: Uint8Array[] = [];
    let stderr: Uint8Array[] = [];

    beforeAll(async () => {
      host = new NodeComputer({
        onStdout: (_pid, data) => { stdout.push(data.slice()); },
        onStderr: (_pid, data) => { stderr.push(data.slice()); },
      });
      await host.start({ from: new Uint8Array(readFileSync(file)) });
    }, 60_000);
    afterAll(async () => { await host.destroy(); });

    /** Runs a Bash command line. Output of its children belongs to it too. */
    async function run(line: string, stdin = new Uint8Array()) {
      stdout = [];
      stderr = [];
      const shell = await host.spawn("/bin/bash", ["bash", "-c", line], {
        env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "TERM=xterm", "LC_ALL=C"],
        cwd: "/tmp", uid: 1000, gid: 1000, stdin,
      });
      const status = await shell.exit;
      return {
        status,
        stdout: new Uint8Array(Buffer.concat(stdout)),
        stderr: Buffer.concat(stderr).toString(),
      };
    }

    async function bytes(line: string, stdin?: Uint8Array): Promise<Uint8Array> {
      const result = await run(line, stdin);
      expect(result.status, `${line}\n${result.stderr}`).toBe(0);
      expect(result.stderr, line).toBe("");
      return result.stdout;
    }
    const line = async (command: string, stdin?: Uint8Array) =>
      Buffer.from(await bytes(command, stdin)).toString();

    /** The complete shell must have every command; the others may lack a package. */
    async function installed(...commands: string[]): Promise<boolean> {
      for (const command of commands) {
        const found = (await run(`command -v ${command}`)).status === 0;
        if (complete) expect(found, `${command} is not installed`).toBe(true);
        else if (!found) return false;
      }
      return true;
    }

    it("gunzip and zcat decompress", async (context) => {
      if (!await installed("gunzip", "zcat")) return context.skip();
      const compressed = new Uint8Array(gzipSync(payload));
      expect(await bytes("gunzip", compressed)).toEqual(payload);
      expect(await bytes("gunzip -c", compressed)).toEqual(payload);
      expect(await bytes("zcat", compressed)).toEqual(payload);
      expect(await bytes("gzip -6 | gunzip", payload)).toEqual(payload);
      // zcat leaves its operand alone; gunzip replaces it.
      expect(await bytes("cat > names.gz; zcat names.gz; test -f names.gz", compressed)).toEqual(payload);
      expect(await bytes("gunzip names.gz; test ! -e names.gz; cat names; rm names")).toEqual(payload);
      expect(await line("gunzip --version | head -n 1")).toBe("gunzip (gzip) 1.13\n");
      expect(await line("zcat --version | head -n 1")).toBe("zcat (gzip) 1.13\n");
      expect((await run("gunzip", text("not compressed"))).status).toBe(1);
    }, 60_000);

    it("funzip extracts the first member of an archive it reads from a pipe", async (context) => {
      if (!await installed("funzip")) return context.skip();
      expect(await bytes("funzip", new Uint8Array(gzipSync(payload)))).toEqual(payload);
      if (!await installed("zip")) return;
      const archive = await bytes("cat > member; zip -q - member; rm member", payload);
      expect(await bytes("funzip", archive)).toEqual(payload);
    }, 60_000);

    it("zipinfo lists an archive", async (context) => {
      if (!await installed("zipinfo", "zip")) return context.skip();
      expect(await line("cat > member; zip -q a.zip member; zipinfo -1 a.zip; rm member a.zip", payload))
        .toBe("member\n");
    }, 60_000);

    it.for([
      ["bzip2", "bunzip2"], ["bzip2", "bzcat"],
      ["xz", "unxz"], ["xz", "xzcat"],
      ["lzma", "unlzma"], ["lzma", "lzcat"],
      ["zstd", "unzstd"], ["zstd", "zstdcat"],
    ])("%s | %s restores its input", async ([compress, decompress], context) => {
      if (!await installed(compress!, decompress!)) return context.skip();
      const compressed = await bytes(compress!, payload);
      expect(compressed).not.toEqual(payload);
      // An .lzma file starts with its properties byte, an .xz file with its name.
      if (compress === "lzma") expect(compressed[0]).toBe(0x5d);
      if (compress === "xz") expect([...compressed.slice(1, 5)]).toEqual([...text("7zXZ")]);
      expect(await bytes(decompress!, compressed)).toEqual(payload);
    }, 60_000);

    it("egrep, fgrep, awk, lex and sh", async () => {
      const words = text("abd\nacd\na.d\n");
      expect(await line("egrep 'a(b|c)'", words)).toBe("abd\nacd\n");
      expect(await line("fgrep a.d", words)).toBe("a.d\n");
      expect(await line("awk -F. 'NF > 1 { print $2 }'", words)).toBe("d\n");
      expect(await line("lex -t | grep -c '^int yylex'", text("%%\n.|\\n ;\n%%\n"))).toMatch(/^[1-9]/);
      // Bash started as sh is in POSIX mode.
      expect(await line("sh -c 'case :$SHELLOPTS: in *:posix:*) echo posix;; esac'")).toBe("posix\n");
    }, 60_000);

    it("dos2unix and unix2dos convert in opposite directions", async () => {
      expect(await line("unix2dos", text("a\nb\n"))).toBe("a\r\nb\r\n");
      expect(await line("dos2unix", text("a\r\nb\r\n"))).toBe("a\nb\n");
    }, 60_000);

    it("captoinfo and infotocap translate in opposite directions", async () => {
      expect(await line("cat > cap; captoinfo cap; rm cap", text("toy|toy terminal:am:co#80:cl=\\E[2J:\n")))
        .toContain("clear=\\E[2J");
      expect(await line("cat > info; infotocap info; rm info", text("toy|toy terminal,\n\tam, cols#80, clear=\\E[2J,\n")))
        .toContain(":cl=\\E[2J:");
    }, 60_000);

    it("every coreutils name runs its own utility", async () => {
      // test answers --version only as `[`; POSIX makes it an operand there.
      const names = COREUTILS_ALIASES.filter(path => path !== "/usr/bin/test");
      const script = names.map(path => `'${path}' --version | head -n 1`).join("\n");
      const expected = names.map(path => `${path.slice(path.lastIndexOf("/") + 1)} (coreutils) 9.6\n`).join("");
      // Upstream's dd leaves out "GNU".
      expect((await line(script)).replaceAll("(GNU coreutils)", "(coreutils)")).toBe(expected);
      expect(await line("test a = a && ! test a = b && echo test")).toBe("test\n");
    }, 120_000);
  });
});
