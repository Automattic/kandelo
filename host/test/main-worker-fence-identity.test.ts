import { describe, expect, it, vi } from "vitest";
import { MockWorkerHandle } from "../src/worker-adapter";
import { createWorkerQuiescence } from "../src/worker-quiescence";
import { ProcessGenerationObservations } from "../src/process-generation-observation";
import { programWorkerEvents } from "../src/program-worker-events";

const PID = 41, OTHER = 73, THREAD = 101;

/** The real listeners of both hosts, with two running images. */
function listenerControl(ptrWidth: 4 | 8) {
  const makeGeneration = () => ({ worker: new MockWorkerHandle(), ptrWidth,
    memory: new WebAssembly.Memory({ initial: 1, maximum: 1 }), memoryLease: {} as never,
    programModule: new WebAssembly.Module(Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0)),
    workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence() });
  const original = makeGeneration(), other = makeGeneration();
  const processes = new Map([[PID, original], [OTHER, other]]);
  const observations = new ProcessGenerationObservations(() => {}); observations.enable();
  observations.admit(PID, original); observations.admit(OTHER, other);
  const mainQuiescent = vi.spyOn(observations, "mainQuiescent");
  const unexpected = () => { throw Error("unexpected non-fence listener path"); };
  const finalizations = vi.fn(), diagnostics = vi.fn(), timerDispatches = vi.fn();
  const failIfDirectWorkerHeldLock = vi.fn(() => false);
  const intentionallyTerminated = new WeakSet<object>(), ended = new WeakSet<object>();
  const events = programWorkerEvents<ReturnType<typeof makeGeneration>>({
    kernel: () => ({ sharedLibraries: { listen() {} }, connectForkResume: unexpected, rememberForkResumeModule: unexpected,
      failIfDirectWorkerHeldLock }) as never,
    current: pid => processes.get(pid),
    intentionallyTerminated,
    programs: {
      hasEnded: image => ended.has(image),
      async failed(pid, image, _cause, status) { finalizations(pid, status, image.worker); },
    },
    observations, traceVfork: unexpected,
    handleVmInterruptTimer: (message, pid, image) => timerDispatches(pid, image, message),
    reportDiagnostic: diagnostics,
  });
  events.listen(original.worker, PID); events.listen(other.worker, OTHER);
  return { original, other, mainQuiescent, finalizations, failIfDirectWorkerHeldLock, diagnostics, timerDispatches, intentionallyTerminated, ended, events,
    replace() { const next = makeGeneration(); processes.set(PID, next); observations.admit(PID, next); events.listen(next.worker, PID); return next; },
  };
}

for (const width of [4, 8] as const) {
  describe(`main-fence identity (${width})`, () => {
    for (const type of ["memory_quiescent", "exec_retired"] as const) {
      const invalid = [
        ["foreign live process PID", { pid: OTHER }],
        ["missing PID", {}],
        ["thread PID without tid", { pid: THREAD }],
        ["string PID", { pid: String(PID) }],
        ["main PID with thread tid", { pid: PID, tid: THREAD }],
        ["main PID with zero tid", { pid: PID, tid: 0 }],
        ["foreign PID with thread tid", { pid: OTHER, tid: THREAD }],
        ["main PID with null tid", { pid: PID, tid: null }],
      ] as const;
      for (const [label, identity] of invalid) it(`${type} rejects ${label}`, () => {
        const r = listenerControl(width);
        r.original.worker.simulateMessage({ type, ...identity });
        expect(r.original.workerQuiescence.settled).toBe(false);
        expect(r.original.execRetirement.settled).toBe(false);
        expect(r.other.workerQuiescence.settled).toBe(false);
        expect(r.other.execRetirement.settled).toBe(false);
        expect(r.mainQuiescent).not.toHaveBeenCalled();
      });
      it(`${type} accepts the genuine main identity only`, () => {
        const r = listenerControl(width);
        r.original.worker.simulateMessage({ type, pid: PID });
        expect(r.original.workerQuiescence.settled).toBe(type === "memory_quiescent");
        expect(r.original.execRetirement.settled).toBe(type === "exec_retired");
        expect(r.other.workerQuiescence.settled).toBe(false);
        expect(r.other.execRetirement.settled).toBe(false);
        if (type === "memory_quiescent") expect(r.mainQuiescent).toHaveBeenCalledExactlyOnceWith(r.original);
        else expect(r.mainQuiescent).not.toHaveBeenCalled();
      });
    }
    it("a Worker that died holding the kernel lock is not reported to the kernel", () => {
      const r = listenerControl(width);
      r.failIfDirectWorkerHeldLock.mockReturnValue(true);
      r.original.worker.simulateMessage({ type: "error", pid: PID, message: "unreachable" });
      expect(r.failIfDirectWorkerHeldLock).toHaveBeenCalledExactlyOnceWith(PID, r.original.memory, PID);
      expect(r.finalizations).not.toHaveBeenCalled();
    });
    it("old Worker ACK cannot settle a replacement generation", () => {
      const r = listenerControl(width), next = r.replace();
      for (const type of ["memory_quiescent", "exec_retired"] as const) r.original.worker.simulateMessage({ type, pid: PID });
      expect(r.original.workerQuiescence.settled).toBe(false); expect(r.original.execRetirement.settled).toBe(false);
      expect(next.workerQuiescence.settled).toBe(false); expect(next.execRetirement.settled).toBe(false);
      expect(r.mainQuiescent).not.toHaveBeenCalled();
      for (const type of ["memory_quiescent", "exec_retired"] as const) {
        for (const identity of [{ pid: OTHER }, {}, { pid: THREAD }, { pid: PID, tid: THREAD }])
          next.worker.simulateMessage({ type, ...identity });
      }
      expect(next.workerQuiescence.settled).toBe(false); expect(next.execRetirement.settled).toBe(false);
      expect(r.other.workerQuiescence.settled).toBe(false); expect(r.other.execRetirement.settled).toBe(false);
      expect(r.mainQuiescent).not.toHaveBeenCalled();
      for (const type of ["memory_quiescent", "exec_retired"] as const) next.worker.simulateMessage({ type, pid: PID });
      expect(next.workerQuiescence.settled).toBe(true); expect(next.execRetirement.settled).toBe(true);
      expect(r.original.workerQuiescence.settled).toBe(false); expect(r.original.execRetirement.settled).toBe(false);
      expect(r.mainQuiescent).toHaveBeenCalledExactlyOnceWith(next);
    });
  });
}

for (const width of [4, 8] as const) {
  describe(`main lifecycle payload identity (${width})`, () => {
    for (const type of ["error","exit","vm_interrupt_timer"] as const) {
      const body={type,message:"control init failure",status:23,seconds:1,timedOutPtr:32,vmInterruptPtr:64};
      for (const [label,identity] of [["foreign PID",{pid:OTHER}],["missing PID",{}],["string PID",{pid:String(PID)}],["thread PID",{pid:THREAD}]] as const) {
        it(`${type} rejects ${label} before lifecycle dispatch`,()=>{
          const r=listenerControl(width);r.original.worker.simulateMessage({...body,...identity});
          expect(r.finalizations).not.toHaveBeenCalled();expect(r.diagnostics).not.toHaveBeenCalled();
          expect(r.timerDispatches).not.toHaveBeenCalled();
          expect(r.original.workerQuiescence.settled).toBe(false);expect(r.other.workerQuiescence.settled).toBe(false);
          r.original.worker.simulateMessage({...body,pid:PID});
          if(type==="vm_interrupt_timer")expect(r.timerDispatches).toHaveBeenCalledExactlyOnceWith(PID,r.original,{...body,pid:PID});
          else expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID,type==="exit"?23:-1,r.original.worker);
        });
      }
      it(`${type} authentic current realm payload remains accepted`,()=>{
        const r=listenerControl(width);r.original.worker.simulateMessage({...body,pid:PID});
        if(type==="vm_interrupt_timer")expect(r.timerDispatches).toHaveBeenCalledExactlyOnceWith(PID,r.original,{...body,pid:PID});
        else expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID,type==="exit"?23:-1,r.original.worker);
      });
      it(`${type} old Worker cannot act on the same-PID replacement`,()=>{
        const r=listenerControl(width),next=r.replace();r.original.worker.simulateMessage({...body,pid:PID});
        expect(r.finalizations).not.toHaveBeenCalled();expect(r.timerDispatches).not.toHaveBeenCalled();expect(r.diagnostics).not.toHaveBeenCalled();
        next.worker.simulateMessage({...body,pid:PID});
        if(type==="vm_interrupt_timer")expect(r.timerDispatches).toHaveBeenCalledExactlyOnceWith(PID,next,{...body,pid:PID});
        else expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID,type==="exit"?23:-1,next.worker);
      });
    }
    for (const kind of ["error","exit"] as const) {
      const emit=(worker:MockWorkerHandle)=>kind==="error"?worker.simulateError(new Error("native Worker event")):worker.simulateExit(7);
      it(`authentic Worker ${kind} EVENT requires no message PID`,()=>{
        const r=listenerControl(width);emit(r.original.worker);
        expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID,139,r.original.worker);
        expect(r.diagnostics).toHaveBeenCalledOnce();expect(r.mainQuiescent).not.toHaveBeenCalled();
      });
      it(`stale Worker ${kind} EVENT cannot affect replacement`,()=>{
        const r=listenerControl(width),next=r.replace();emit(r.original.worker);
        expect(r.finalizations).not.toHaveBeenCalled();expect(r.diagnostics).not.toHaveBeenCalled();
        emit(next.worker);expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID,139,next.worker);
      });
      it(`a program that is ending needs no second reason from a Worker ${kind} EVENT`,()=>{
        const r=listenerControl(width);r.ended.add(r.original);emit(r.original.worker);
        expect(r.finalizations).not.toHaveBeenCalled();expect(r.diagnostics).not.toHaveBeenCalled();
      });
      it(`intentional termination suppresses Worker ${kind} EVENT`,()=>{
        const r=listenerControl(width);r.intentionallyTerminated.add(r.original.worker);emit(r.original.worker);
        expect(r.finalizations).not.toHaveBeenCalled();expect(r.diagnostics).not.toHaveBeenCalled();
      });
    }
  });
}

it("ends a process whose Worker could not start, even if nobody can be told", () => {
  const r = listenerControl(4);
  r.diagnostics.mockImplementation(() => { throw Error("closed port"); });
  expect(r.events.failStart(PID, r.original.worker, "launch", new Error("out of memory"))).toBe(true);
  expect(r.finalizations).toHaveBeenCalledExactlyOnceWith(PID, 137, r.original.worker);
});
