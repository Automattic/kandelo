// WebAssembly.Module.imports() and WebAssembly.Module.exports() on modules
// that import or export a table whose element type is anyref or exnref.
//
// Each module below is valid and compiles. The JS API requires imports()
// and exports() to return one descriptor per import or export, so for every
// module the answer is one descriptor named "x" of kind "table". An affected
// engine throws a TypeError instead ("unable to produce import descriptors
// for the given module").
//
// Tables of funcref and externref are the controls: if they do not reflect
// correctly, the probe cannot judge the subjects and says "inconclusive".
//
// Runs as a classic script in a page (repro.html), or alone in a JavaScript
// shell: `jsc probe.js`, `node probe.js`, `bun probe.js`.
(function () {
  const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]; // magic, version 1

  // (module (import "env" "x" (table 1 <element>)))
  function tableImport(element) {
    return new Uint8Array([
      ...header,
      0x02, 0x0b, 0x01,       // import section, 11 bytes, 1 import
      0x03, 0x65, 0x6e, 0x76, //   module "env"
      0x01, 0x78,             //   name "x"
      0x01, element,          //   kind table, element type
      0x00, 0x01,             //   limits: minimum 1, no maximum
    ]);
  }

  // (module (table 1 <element>) (export "x" (table 0)))
  function tableExport(element) {
    return new Uint8Array([
      ...header,
      0x04, 0x04, 0x01,       // table section, 4 bytes, 1 table
      element, 0x00, 0x01,    //   element type, limits: minimum 1
      0x07, 0x05, 0x01,       // export section, 5 bytes, 1 export
      0x01, 0x78,             //   name "x"
      0x01, 0x00,             //   kind table, index 0
    ]);
  }

  const elements = [
    { name: 'funcref', code: 0x70, control: true },
    { name: 'externref', code: 0x6f, control: true },
    { name: 'anyref', code: 0x6e, control: false },
    { name: 'exnref', code: 0x69, control: false },
  ];

  function reflect(kind, element) {
    const bytes = kind === 'imports' ? tableImport(element.code) : tableExport(element.code);
    const label = `${element.name} table ${kind === 'imports' ? 'import' : 'export'}`;
    let module;
    try {
      module = new WebAssembly.Module(bytes);
    } catch (error) {
      return { label, control: element.control, outcome: 'compile-failed', note: String(error) };
    }
    let descriptors;
    try {
      descriptors = WebAssembly.Module[kind](module);
    } catch (error) {
      return { label, control: element.control, outcome: 'threw', note: String(error) };
    }
    const d = descriptors[0];
    const correct = descriptors.length === 1 && d.name === 'x' && d.kind === 'table' &&
      (kind === 'exports' || d.module === 'env');
    return {
      label,
      control: element.control,
      outcome: correct ? 'correct' : 'wrong',
      note: JSON.stringify(descriptors),
    };
  }

  function judge() {
    const results = [];
    for (const element of elements) {
      results.push(reflect('imports', element), reflect('exports', element));
    }
    const details = results.map((r) => `${r.label}: ${r.outcome} ${r.note}`).join('; ');
    const controls = results.filter((r) => r.control);
    const subjects = results.filter((r) => !r.control);
    // Every module must compile, and the controls must reflect, or the
    // probe has not reached the operation it tests.
    if (results.some((r) => r.outcome === 'compile-failed') ||
        controls.some((r) => r.outcome !== 'correct')) {
      return { verdict: 'inconclusive', details };
    }
    if (subjects.some((r) => r.outcome === 'threw')) return { verdict: 'reproduced', details };
    if (subjects.every((r) => r.outcome === 'correct')) return { verdict: 'not-reproduced', details };
    return { verdict: 'inconclusive', details };
  }

  globalThis.judgeModuleReflection = judge;

  if (typeof window === 'undefined') {
    const out = typeof console !== 'undefined' ? (s) => console.log(s) : print;
    const result = judge();
    for (const part of result.details.split('; ')) out(part);
    out(`verdict: ${result.verdict}`);
  }
})();
