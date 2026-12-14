// Upper bound: bundle the Node process-worker entry with modules matching a
// pattern replaced by proxies that throw if used, then report sizes.
import { build } from "esbuild";
const [entry, out, pattern] = process.argv.slice(2);
const re = new RegExp(pattern);
const stub = { name: "stub", setup(b) {
  b.onLoad({ filter: /\.ts$/ }, (args) => re.test(args.path) && !args.path.endsWith(entry.split("/").pop())
    ? { contents: "const h={get:(t,k)=>k===Symbol.toPrimitive?undefined:new Proxy(function(){},h),apply:()=>new Proxy(function(){},h),construct:()=>new Proxy({},h)}; export default new Proxy(function(){},h);", loader: "js" }
    : undefined);
}};
const r = await build({ entryPoints: [entry], bundle: true, platform: "node", format: "esm", target: "es2022", outfile: out, plugins: [stub], logLevel: "error", metafile: true });
console.log(Object.values(r.metafile.outputs)[0].bytes);
