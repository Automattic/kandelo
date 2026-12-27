import { forkCoreWithoutKernel } from "./support/fork-core-without-kernel";
import { describe, expect, it } from "vitest";
import {
  ForkActivationRegistry,
  type ForkActivationExceptionProvider,
  type ForkActivationRegistration,
} from "../src/fork-activation-registry";
import {
  ForkExceptionBroker,
} from "../src/fork-exception-provider";
import {
  ForkModuleStateArena,
} from "../src/fork-module-state";

const PAGE_SIZE = 65_536;

function emptyCatalog(): WebAssembly.Table {
  return new WebAssembly.Table({
    element: "anyfunc",
    initial: 0,
    maximum: 0,
  });
}

function registration(
  activationId: number,
  exceptionProvider: ForkActivationExceptionProvider,
): ForkActivationRegistration {
  return {
    activationId,
    instance: { exports: {} } as unknown as WebAssembly.Instance,
    templateId: new Uint8Array(32).fill(activationId + 1),
    functionCatalog: emptyCatalog(),
    staticRootCatalog: new WebAssembly.Table({
      element: "externref",
      initial: 0,
      maximum: 0,
    }),
    staticRootHarvest: () => {},
    moduleState: {
      bootstrap: () => {},
      save: () => {},
      restore: () => {},
      finishRestore: () => {},
      saveTables: () => {},
      restoreTables: () => {},
    },
    exceptionProvider,
  };
}

function activeRegistry(
  providers: readonly [number, ForkActivationExceptionProvider][],
): {
  registry: ForkActivationRegistry;
  arena: ForkModuleStateArena;
} {
  const memory = new WebAssembly.Memory({ initial: 16 });
  let next = PAGE_SIZE;
  const allocate = (size: number): number => {
    const address = next;
    next += size;
    return address;
  };
  const registry = new ForkActivationRegistry(
    memory,
    "exception broker test",
    forkCoreWithoutKernel(memory),
    allocate,
    () => {},
  );
  for (const [activationId, provider] of providers) {
    registry.registerActivation(registration(activationId, provider));
  }
  const arena = new ForkModuleStateArena(
    memory,
    4,
    allocate,
    () => {},
    "exception broker arena",
  );
  arena.begin();
  registry.beginCapture(arena);
  return { registry, arena };
}

function provider(options: {
  throwValue: unknown;
  encodeIngress?: (token: number) => number;
}): ForkActivationExceptionProvider {
  return {
    throwSlot(): never {
      throw options.throwValue;
    },
    throwRecipe(): never {
      throw options.throwValue;
    },
    encodeIngress: options.encodeIngress ?? (() => 0),
    clear: () => {},
    abort: () => {},
  };
}

describe("ForkExceptionBroker", () => {
  it("probes providers in activation order and terminates nested unknown probes", () => {
    const exception = Object.freeze({ exact: "exception" });
    const order: number[] = [];
    let broker: ForkExceptionBroker;
    const first = provider({
      throwValue: exception,
      encodeIngress() {
        order.push(1);
        // This is the callback made by the candidate codec's CatchAllRef
        // fallback. The broker recognizes the active identity and returns the
        // explicit not-owned sentinel instead of recursing.
        return broker.encodeFromSlot(1, 0);
      },
    });
    const owner = provider({
      throwValue: exception,
      encodeIngress() {
        order.push(2);
        return 17;
      },
    });
    const source = provider({ throwValue: exception });
    const { registry } = activeRegistry([
      [2, owner],
      [0, source],
      [1, first],
    ]);
    broker = new ForkExceptionBroker(registry, "deterministic broker");

    expect(broker.encodeFromSlot(0, 0)).toBe(17);
    expect(order).toEqual([1, 2]);
    registry.abort();
  });

  it("refuses to fork with a caught JavaScript error", () => {
    const { registry } = activeRegistry([[0, provider({ throwValue: new Error("caught") })]]);
    const broker = new ForkExceptionBroker(registry, "caught error broker");
    expect(() => broker.encodeFromSlot(0, 0))
      .toThrow("fork: the program holds a caught error of its host, which a child cannot have");
    registry.abort();
  });
});
