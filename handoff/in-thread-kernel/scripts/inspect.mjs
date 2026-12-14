import { readFileSync } from "fs";
const m = new WebAssembly.Module(readFileSync(process.argv[2]));
console.log(WebAssembly.Module.imports(m).filter(i => i.kind === "memory"));
console.log(WebAssembly.Module.exports(m).filter(e => /on_stack|locked_step/.test(e.name)));
