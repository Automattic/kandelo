/**
 * A download that failed is tried again when a program opens the file or starts
 * the program anew. Without that, a lost moment of network made a program
 * unusable until the computer was restarted.
 */
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { zipSync } from "fflate";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { ERRNO } from "../src/generated/abi";
import { NodeKernelHost, type NodeMachineOptions, internals, nodeOptions } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const text = (value: string) => new TextEncoder().encode(value);
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
const fixtures: ReturnType<typeof compileSdkFixture>[] = [];
beforeAll(() => {
  for (const name of ["download-again", "exec-exit-target"]) {
    fixtures.push(compileSdkFixture(new URL(`./fixtures/${name === "exec-exit-target" ? "grouped-sdk-exec-exit-target" : name}.c`, import.meta.url)));
  }
}, 240_000);
afterAll(() => { for (const fixture of fixtures) fixture.cleanup(); });

const ends: (() => unknown)[] = [];
afterEach(async () => { for (const end of ends.splice(0).reverse()) await end(); });

/** Serves `files` once `works`, and before that fails as a site can. */
async function site(files: Record<string, Uint8Array>, how: "breaks" | "is not found" | "is wrong") {
  const state = { works: false, asked: [] as string[], url: "" };
  const server = createServer((request, response) => {
    state.asked.push(request.url!);
    const body = files[request.url!]!;
    if (state.works) response.end(body);
    else if (how === "breaks") request.socket.destroy();
    else if (how === "is wrong") response.end(body.map((byte) => byte ^ 1));
    else { response.statusCode = 404; response.end(); }
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  ends.push(() => { server.closeAllConnections(); server.close(); });
  state.url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  return state;
}

async function machine(image: KandeloImageFs, options: NodeMachineOptions = {}) {
  const host = new NodeKernelHost(...nodeOptions({ ...options }));
  ends.push(() => host.destroy());
  await host.start({ from: await image.saveImage() });
  return host;
}

// How often a site is asked before a use fails: a broken connection three
// times, wrong bytes a second time past the caches.
describe.each([["breaks", 3], ["is not found", 1], ["is wrong", 2]] as const)("a download that %s", (how, tries) => {
  it("is tried again for a new open and a new start, not for the file that is open", async () => {
    const late = new Uint8Array(readFileSync(fixtures[1]!.programPath));
    const files = { "/data": text("good"), "/late": late };
    const web = await site(files, how);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/use", readFileSync(fixtures[0]!.programPath), 0o755);
    image.registerLazyFile("/data", `${web.url}/data`, 4, 0o644, sha256(files["/data"]));
    image.registerLazyFile("/bin/late", `${web.url}/late`, late.length, 0o755, sha256(late));
    let out = "", round = Promise.withResolvers<void>();
    const host = await machine(image, {
      onStdout: (_pid, data) => { out += new TextDecoder().decode(data); if (out.includes("start: ")) round.resolve(); },
    });
    const { pid, exit } = await host.spawn("/bin/use", ["use"], { stdin: "open" });
    await round.promise;
    expect(out).toBe("first: I/O error\nfirst: I/O error\nstart: I/O error -1\n");
    expect(web.asked).toEqual([...Array(tries).fill("/data"), ...Array(tries).fill("/late")]);
    web.asked.length = 0;
    web.works = true;
    out = "";
    host.appendStdinData(pid, text("\n"));
    expect(await exit, out).toBe(0);
    // The file that was open shares what the new open brought.
    expect(out).toBe(`first: I/O error\nsecond: good\nfirst: good\nstart: No error information ${173 << 8}\n`);
    expect(web.asked).toEqual(["/data", "/late"]);
  }, 60_000);
});

it("a package that is gone is asked for once by an owner who reads many files", async () => {
  const names = ["a", "b", "c"];
  const zip = zipSync(Object.fromEntries(names.map((name) => [name, text(name.repeat(4))])));
  const web = await site({ "/pkg.zip": zip }, "is not found");
  const image = KandeloImageFs.create();
  image.registerLazyArchive({
    url: `${web.url}/pkg.zip`, entries: parseZipCentralDirectory(zip), mountPrefix: "/pkg/", integrity: { sha256: sha256(zip), bytes: zip.length },
  });
  const host = await machine(image);
  const readAll = () => Promise.all(names.map((name) => internals(host).readFileRangeFromVfs(`/pkg/${name}`, 0, 4, { retryDownload: false })
    .then((bytes) => new TextDecoder().decode(bytes!), (error) => error.errno)));
  expect(await readAll()).toEqual([ERRNO.ENODATA, ERRNO.ENODATA, ERRNO.ENODATA]);
  expect(web.asked).toHaveLength(1);
  web.works = true;
  expect(await readAll()).toEqual([ERRNO.ENODATA, ERRNO.ENODATA, ERRNO.ENODATA]);
  await internals(host).retryDownloads();
  expect(await readAll()).toEqual(["aaaa", "bbbb", "cccc"]);
  expect(web.asked).toHaveLength(2);
}, 60_000);

it("a read of the owner asks again by itself", async () => {
  const web = await site({ "/data": text("good") }, "breaks");
  const image = KandeloImageFs.create();
  image.registerLazyFile("/data", `${web.url}/data`, 4, 0o644, sha256(text("good")));
  const host = await machine(image);
  await expect(host.readFileFromVfs("/data")).rejects.toMatchObject({ errno: ERRNO.ENODATA });
  web.works = true;
  expect(new TextDecoder().decode((await host.readFileFromVfs("/data"))!)).toBe("good");
}, 60_000);
