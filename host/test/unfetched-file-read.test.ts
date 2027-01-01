/**
 * A computer's owner reads a file whose bytes the image only points to, and
 * they do not come. That is another answer than for a file that cannot be
 * read, and a file that somebody wrote never gives it.
 */
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { afterEach, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ERRNO } from "../src/generated/abi";
import { NodeComputer, internals } from "../src/owner/node/computer";

const ends: (() => unknown)[] = [];
afterEach(async () => { for (const end of ends.splice(0).reverse()) await end(); });

it.each([
  ["is not found", 404, "x"],
  ["is another file", 200, "other"],
])("answers ENODATA for a download that %s", async (_how, status, body) => {
  const server = createServer((_request, response) => { response.statusCode = status; response.end(body); });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  ends.push(() => server.close());
  const address = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  const image = KandeloImageFs.create();
  for (const name of ["kept", "written"]) image.registerLazyFile(`/${name}`, `${address}/${name}`, 5, 0o644, "11".repeat(32));
  const host = new NodeComputer();
  ends.push(() => host.destroy());
  await host.start({ from: await image.saveImage() });

  await host.writeFileToVfs("/written", new TextEncoder().encode("mine"));
  await expect(internals(host).readFileRangeFromVfs("/kept", 0, 5)).rejects.toMatchObject({ errno: ERRNO.ENODATA });
  expect(new TextDecoder().decode((await internals(host).readFileRangeFromVfs("/written", 0, 5))!)).toBe("mine");
}, 60_000);
