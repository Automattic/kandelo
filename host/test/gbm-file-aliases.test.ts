import {expect,it} from "vitest";
import {compileSdkFixture} from "./support/compile-sdk-fixture";
import {runCentralizedProgram} from "./centralized-test-helper";
it("retains shared GEM names across GBM device aliases through the normal wasm32 SDK",async()=>{
  const fixture=compileSdkFixture(new URL("./fixtures/gbm-file-aliases.c",import.meta.url),["-lgbm", "-ldrm"],{arch:"wasm32"});
  try {
    const result=await runCentralizedProgram({programPath:fixture.programPath,useDefaultRootfs:false,grouped:true,timeout:30000});
    expect(result.exitCode,result.stdout+result.stderr).toBe(0);
    expect(result.stderr).toBe("");
    expect(result.stdout.trim()).toBe("OK GBM file aliases retain shared GEM names and independent files stay separate");
  } finally {fixture.cleanup();}
},90000);
// A wasm64 program always runs ordinary: memory groups and kgpu are
// memory32 only. On a display computer an ordinary process's dumb buffer is
// refused with EOPNOTSUPP (docs/architecture.md, "Dumb buffers on a display
// computer are memory-group storage"), so the fixture's first BO fails.
it("refuses a wasm64 program's GBM buffer with EOPNOTSUPP through the normal wasm64 SDK",async()=>{
  const fixture=compileSdkFixture(new URL("./fixtures/gbm-file-aliases.c",import.meta.url),["-lgbm", "-ldrm"],{arch:"wasm64"});
  try {
    const result=await runCentralizedProgram({programPath:fixture.programPath,useDefaultRootfs:false,grouped:true,timeout:30000});
    expect(result.exitCode,result.stdout+result.stderr).toBe(1);
    expect(result.stderr).toMatch(/^line \d+: original errno=95$/m);
    expect(result.stdout).toBe("");
  } finally {fixture.cleanup();}
},90000);
