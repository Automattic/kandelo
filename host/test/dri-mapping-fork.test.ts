import {expect,it} from "vitest";
import {compileSdkFixture} from "./support/compile-sdk-fixture";
import {runCentralizedProgram} from "./centralized-test-helper";
// A dumb buffer is display storage, which a kgpu display computer (every
// computer since the Rust GPU switch) gives only to a grouped process, and
// memory groups are memory32 only: wasm64 has no KMS display (architecture
// Known gaps, "wasm32 only").
it.each(["wasm32"] as const)("retains and synchronizes inherited CPU mappings through the normal %s SDK",async arch=>{
  const fixture=compileSdkFixture(new URL("./fixtures/dri-mapping-fork.c",import.meta.url),[],{arch,forkInstrument:true});
  try {
    const result=await runCentralizedProgram({programPath:fixture.programPath,useDefaultRootfs:false,timeout:30000,grouped:true});
    expect(result.exitCode,result.stdout+result.stderr).toBe(0);
    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n")).toEqual([
      "OK inherited DRI mapping survives descriptor and writer retirement",
      "OK middle-unmap fragments retain storage offsets across fork",
      "OK prefix and suffix unmaps preserve the surviving mapping across fork",
      "OK fixed anonymous replacement retires only the replaced DRI interval",
      "OK fixed file replacement retires only the replaced DRI interval",
      "OK device remap shrink retains storage and rejects expansion without side effects",
      "OK fixed device replacement preserves unrelated BO bytes across fork",
      "OK fixed PRIME replacement preserves alias storage across fork",
    ]);
  } finally {fixture.cleanup();}
},90000);
