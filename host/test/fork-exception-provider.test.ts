import { forkCoreWithoutKernel } from "./support/fork-core-without-kernel";
import { describe, expect, it } from "vitest";
import {
  ForkActivationRegistry,
  type ForkActivationExceptionProvider,
  type ForkActivationRegistration,
} from "../src/program/fork-activation-registry";
import {
  ForkExceptionBroker,
} from "../src/program/fork-exception-provider";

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
    bootstrap: () => {},
    exceptionProvider,
  };
}

function activeRegistry(
  providers: readonly [number, ForkActivationExceptionProvider][],
): ForkActivationRegistry {
  const registry = new ForkActivationRegistry(
    "exception broker test",
    forkCoreWithoutKernel(new WebAssembly.Memory({ initial: 16 })),
  );
  for (const [activationId, provider] of providers) {
    registry.registerActivation(registration(activationId, provider), { prefix: 8 });
  }
  registry.steps({}).references("begin");
  return registry;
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
    materialize: () => {},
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
    const registry = activeRegistry([
      [2, owner],
      [0, source],
      [1, first],
    ]);
    broker = new ForkExceptionBroker(registry, "deterministic broker");

    expect(broker.encodeFromSlot(0, 0)).toBe(17);
    expect(order).toEqual([1, 2]);
    registry.steps({}).references("abort");
  });

  it("refuses to fork with a caught JavaScript error", () => {
    const registry = activeRegistry([[0, provider({ throwValue: new Error("caught") })]]);
    const broker = new ForkExceptionBroker(registry, "caught error broker");
    expect(() => broker.encodeFromSlot(0, 0))
      .toThrow("fork: the program holds a caught error of its host, which a child cannot have");
    registry.steps({}).references("abort");
  });
});
