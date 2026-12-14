import { build } from "esbuild";
const r = await build({ entryPoints: [process.argv[2]], bundle: true, platform: process.argv[3] ?? "node", format: "esm", target: "es2022", write: false, metafile: true, outfile: "/x/out.mjs", logLevel: "silent" });
const out = Object.values(r.metafile.outputs)[0];
console.log("total", out.bytes);
const rows = Object.entries(out.inputs).map(([k, v]) => [v.bytesInOutput, k]).sort((a, b) => b[0] - a[0]);
for (const [b, k] of rows.slice(0, 25)) console.log(String(b).padStart(8), k);
