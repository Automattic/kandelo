import { describe, expect, it } from "vitest";
import type { DlopenSupport } from "../src/program/main";
import {
  __testCreateProcessTableReplicationOwner,
} from "../src/program/main";
import type { LibraryList, ProcessLibraries, TableChange } from "../src/program/process-libraries";
import { libraryListFixture } from "./support/library-list";
import type { ForkActivationRegistry } from "../src/program/fork-activation-registry";

interface TestTableReplicationOwner {
  beginMutation(): bigint;
  commit(
    activationId: number,
    ownerId: number,
    firstIndex: number | bigint,
    length: number | bigint,
  ): void;
  reconcileNow(): number;
}

function dlopenFixture(libraries: ProcessLibraries): DlopenSupport {
  let writerDepth = 0;
  let readerDepth = 0;
  let writerObserver = () => {};
  return {
    imports: {},
    readForkState: () => libraries.read(),
    replayDlopens: () => {},
    resetForkChildLock: () => {},
    libraries,
    acquireArchiveWriter: () => {
      if (writerDepth++ === 0) writerObserver();
    },
    releaseArchiveWriter: () => {
      if (writerDepth <= 0) throw new Error("writer underflow");
      writerDepth--;
    },
    acquireArchiveReader: () => { readerDepth++; },
    releaseArchiveReader: () => {
      if (readerDepth <= 0) throw new Error("reader underflow");
      readerDepth--;
    },
    withArchiveWriter: <T>(operation: () => T): T => {
      if (writerDepth++ === 0) writerObserver();
      try {
        return operation();
      } finally {
        writerDepth--;
      }
    },
    withArchiveReader: <T>(operation: () => T): T => {
      readerDepth++;
      try {
        return operation();
      } finally {
        readerDepth--;
      }
    },
    writerOwned: () => writerDepth > 0,
    setWriterAcquireObserver: (observer) => { writerObserver = observer; },
    setOperationAbortObserver: () => {},
    setCommitObserver: () => {},
  };
}

function patch(): TableChange {
  return {
    activationId: 0,
    ownerId: 1,
    start: 0,
    tableLength: 1,
    runs: [{
      length: 1,
      function: { activationId: 0, ordinal: 0 },
    }],
  };
}

describe("process table replication publication", () => {
  it("uses patches normally and transparently compacts at the journal bound", () => {
    const libraries = libraryListFixture().worker();
    const dlopen = dlopenFixture(libraries);
    let checkpoints = 0;
    let typedFallback = false;
    const registry = {
      captureFuncrefTablePatch: () => typedFallback ? null : patch(),
      captureTableState: () => {
        checkpoints++;
        return 512;
      },
      restoreTableState: () => {},
      applyFuncrefTablePatch: () => {},
    } as unknown as ForkActivationRegistry;
    const owner = __testCreateProcessTableReplicationOwner({
      generationAddress: 64,
      registry,
      dlopen,
      releaseTableState: () => {},
      materializeModules: () => {},
      restoreSnapshots: true,
      label: "patch writer",
    }) as TestTableReplicationOwner;

    for (let index = 0; index < 256; index++) {
      owner.beginMutation();
      owner.commit(0, 1, 0, 1);
    }
    expect(libraries.read().tableChanges).toHaveLength(256);
    expect(checkpoints).toBe(0);

    owner.beginMutation();
    owner.commit(0, 1, 0, 1);
    expect(checkpoints).toBe(1);
    expect(libraries.read()).toMatchObject({
      savedTable: 512,
      tableChanges: [],
    });

    typedFallback = true;
    owner.beginMutation();
    owner.commit(0, 1, 0, 1);
    expect(checkpoints).toBe(2);
    expect(libraries.read().tableChanges).toEqual([]);
  });

  it("skips only the fork child's copied baseline and applies later patches", () => {
    const libraries = libraryListFixture().worker();
    libraries.addTableChange(patch());
    const applied: number[] = [];
    const registry = {
      applyFuncrefTablePatch: (value: LibraryList["tableChanges"][number]) => {
        applied.push(value.generation);
      },
      restoreTableState: () => {
        throw new Error("fork child must use its normal KFMS capture");
      },
    } as unknown as ForkActivationRegistry;
    const child = __testCreateProcessTableReplicationOwner({
      generationAddress: 64,
      registry,
      dlopen: dlopenFixture(libraries),
      releaseTableState: () => {},
      materializeModules: () => {},
      restoreSnapshots: false,
      label: "fork child patch reader",
    }) as TestTableReplicationOwner;

    child.reconcileNow();
    expect(applied).toEqual([]);
    libraries.addTableChange(patch());
    child.reconcileNow();
    expect(applied).toEqual([2]);
  });

  it("observes a borrowed immutable generation without acquiring its writer", () => {
    const libraries = libraryListFixture().worker();
    libraries.addTableChange(patch());
    const dlopen = dlopenFixture(libraries);
    let writerAcquisitions = 0;
    dlopen.withArchiveWriter = <T>(_operation: () => T): T => {
      writerAcquisitions++;
      throw new Error("borrowed snapshot attempted archive mutation");
    };
    dlopen.acquireArchiveWriter = () => {
      writerAcquisitions++;
      throw new Error("borrowed snapshot attempted archive mutation");
    };
    const child = __testCreateProcessTableReplicationOwner({
      generationAddress: 64,
      registry: {
        restoreTableState: () => {},
        applyFuncrefTablePatch: () => {},
      } as unknown as ForkActivationRegistry,
      dlopen,
      releaseTableState: () => {},
      materializeModules: () => {
        throw new Error("borrowed snapshot was already materialized");
      },
      restoreSnapshots: false,
      borrowedImmutableSnapshot: true,
      label: "borrowed vfork child",
    }) as TestTableReplicationOwner;

    expect(child.reconcileNow()).toBe(libraries.generation());
    expect(writerAcquisitions).toBe(0);
    expect(() => child.beginMutation()).toThrow(
      "borrowed snapshot attempted archive mutation",
    );
    expect(writerAcquisitions).toBe(1);
  });
});
