import { readFileSync } from "node:fs";

import ts from "typescript";
import { describe, expect, it } from "vitest";

const ENTRY_SOURCES = [
  "../src/browser-kernel-worker-entry.ts",
  "../src/node-kernel-worker-entry.ts",
] as const;

// The rest come from `runtime.callbacks()`, which both entries spread.
const REQUIRED_KERNEL_CALLBACKS = [
  "...runtime.callbacks()",
  "onGpuDeviceState",
  "onHostDiagnostic",
  "onKernelFatal",
  "onProcessMemoryTarget",
] as const;

// These names denote raw Wasm authority or mutable queues whose invariants
// belong to CentralizedKernelWorker. An entry adapter may invoke the reviewed
// public API, but must not recover these members through a structural cast.
const FORBIDDEN_WORKER_MEMBERS = new Set([
  "kernel",
  "kernelEntryGate",
  "kernelInstance",
  "kernelMemory",
  "largeTransferScratchInUse",
  "pendingPipeReaders",
  "pendingPipeWriters",
  "processes",
  "retrySyscall",
  "scheduleWakeBlockedRetries",
  "scratchOffset",
  "scratchRegion",
  "tcpScratchRegion",
]);

// Shared helpers an entry may hand `kernelWorker` to. Each is declared in
// `process-lifecycle.ts` (so both entries share one implementation) and takes
// the worker as a `CentralizedKernelWorker` parameter it uses only through
// public ingress: `configureRootfsOverlayFromImage` calls
// `configureRootfsOverlay`, `prepareProcessPty` sets up and subscribes
// to a PTY through its public operations, `readRootfsFileWithRetry` calls
// `rootfsReadFile`, and `readNamespaceFileWithRetry` calls
// `rootfsInspectFile`; the ranged reader calls `rootfsInspectFileRange` through
// the same entry-gated retry path; and `prepareProcessPty` calls `setupPty`,
// `ptySetWinsize` and `onPtyOutput`. The declaration check keeps these helpers
// where both entries share them.
const REVIEWED_KERNEL_WORKER_HELPERS = new Set([
  "configureRootfsOverlayFromImage",
  "prepareProcessPty",
  "readRootfsFileWithRetry",
  "readNamespaceFileWithRetry",
  "readNamespaceFileRangeWithRetry",
  "prepareProcessPty",
]);

type Finding = {
  readonly line: number;
  readonly message: string;
};

function unwrapExpression(expression: ts.Expression): ts.Expression {
  let current = expression;
  while (
    ts.isParenthesizedExpression(current)
    || ts.isAsExpression(current)
    || ts.isTypeAssertionExpression(current)
    || ts.isNonNullExpression(current)
    || ts.isSatisfiesExpression(current)
  ) {
    current = current.expression;
  }
  return current;
}

function isKernelWorker(expression: ts.Expression): boolean {
  const unwrapped = unwrapExpression(expression);
  return ts.isIdentifier(unwrapped) && unwrapped.text === "kernelWorker";
}

function memberName(
  expression: ts.PropertyAccessExpression | ts.ElementAccessExpression,
): string | null {
  if (ts.isPropertyAccessExpression(expression)) {
    return expression.name.text;
  }
  const argument = expression.argumentExpression === undefined
    ? undefined
    : unwrapExpression(expression.argumentExpression);
  return argument !== undefined && (
    ts.isStringLiteral(argument)
    || ts.isNumericLiteral(argument)
  )
    ? argument.text
    : null;
}

function auditEntrySource(sourceText: string, fileName: string): Finding[] {
  const source = ts.createSourceFile(
    fileName,
    sourceText,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );
  const findings: Finding[] = [];
  const report = (node: ts.Node, message: string): void => {
    findings.push({
      line: source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1,
      message,
    });
  };

  const visit = (node: ts.Node): void => {
    if (
      (ts.isAsExpression(node) || ts.isTypeAssertionExpression(node))
      && isKernelWorker(node.expression)
    ) {
      report(
        node,
        "kernelWorker must not be structurally cast to recover hidden authority",
      );
    }

    if (
      ts.isVariableDeclaration(node)
      && node.initializer !== undefined
      && isKernelWorker(node.initializer)
      && (!ts.isIdentifier(node.name) || node.name.text !== "kernelWorker")
    ) {
      report(
        node,
        "kernelWorker must not be aliased outside its reviewed public surface",
      );
    }

    if (
      (ts.isPropertyAccessExpression(node)
        || ts.isElementAccessExpression(node))
    ) {
      const name = memberName(node);
      if (name === "exports") {
        report(
          node,
          "worker entry roots must not invoke WebAssembly exports directly",
        );
      }
      if (isKernelWorker(node.expression)) {
        if (name === null) {
          report(
            node,
            "kernelWorker members must not use computed dynamic access",
          );
        } else if (FORBIDDEN_WORKER_MEMBERS.has(name)) {
          report(
            node,
            `kernelWorker.${name} bypasses its reviewed public ingress`,
          );
        }
      }
    }

    if (
      ts.isCallExpression(node)
      && node.arguments.some((argument) => isKernelWorker(argument))
      && !(
        ts.isIdentifier(node.expression)
        && REVIEWED_KERNEL_WORKER_HELPERS.has(node.expression.text)
      )
    ) {
      report(
        node,
        "kernelWorker must not escape as an argument to an unreviewed helper",
      );
    }

    if (
      ts.isReturnStatement(node)
      && node.expression !== undefined
      && isKernelWorker(node.expression)
    ) {
      report(node, "kernelWorker must not escape from a worker entry root");
    }

    ts.forEachChild(node, visit);
  };
  visit(source);
  return findings;
}

function kernelCallbackNames(sourceText: string, fileName: string): string[] {
  const source = ts.createSourceFile(
    fileName,
    sourceText,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );
  const callbackSets: string[][] = [];

  const visit = (node: ts.Node): void => {
    if (
      ts.isNewExpression(node)
      && ts.isIdentifier(unwrapExpression(node.expression))
      && unwrapExpression(node.expression).text === "CentralizedKernelWorker"
    ) {
      const callbacks = node.arguments?.[2];
      if (callbacks !== undefined && ts.isObjectLiteralExpression(callbacks)) {
        callbackSets.push(callbacks.properties.flatMap((property) => {
          if (ts.isSpreadAssignment(property)) return [property.getText(source)];
          if (
            !ts.isPropertyAssignment(property)
            && !ts.isShorthandPropertyAssignment(property)
            && !ts.isMethodDeclaration(property)
          ) {
            return [];
          }
          const name = property.name;
          if (
            ts.isIdentifier(name)
            || ts.isStringLiteral(name)
            || ts.isNumericLiteral(name)
          ) {
            return [name.text];
          }
          return [];
        }).sort());
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(source);

  expect(
    callbackSets,
    `${fileName} must construct exactly one CentralizedKernelWorker`,
  ).toHaveLength(1);
  return callbackSets[0]!;
}

describe("kernel worker entry-root authority contract", () => {
  it.each(ENTRY_SOURCES)(
    "%s uses only the reviewed worker surface",
    (relativePath) => {
      const url = new URL(relativePath, import.meta.url);
      const sourceText = readFileSync(url, "utf8");
      const findings = auditEntrySource(sourceText, url.pathname);

      expect(findings).toEqual([]);
    },
  );

  it("keeps the Node and browser kernel callback roots in parity", () => {
    const callbackSets = ENTRY_SOURCES.map((relativePath) => {
      const url = new URL(relativePath, import.meta.url);
      const sourceText = readFileSync(url, "utf8");
      return kernelCallbackNames(sourceText, url.pathname);
    });

    expect(callbackSets[0]).toEqual([...REQUIRED_KERNEL_CALLBACKS]);
    expect(callbackSets[1]).toEqual(callbackSets[0]);
  });

  it("declares every reviewed kernelWorker helper in the shared lifecycle", () => {
    const url = new URL("../src/process-lifecycle.ts", import.meta.url);
    const source = ts.createSourceFile(
      url.pathname,
      readFileSync(url, "utf8"),
      ts.ScriptTarget.Latest,
      true,
      ts.ScriptKind.TS,
    );
    const declared = new Map<string, string | undefined>();
    for (const statement of source.statements) {
      if (
        ts.isFunctionDeclaration(statement)
        && statement.name !== undefined
        && statement.modifiers?.some(
          (modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword,
        )
      ) {
        declared.set(
          statement.name.text,
          statement.parameters[0]?.type?.getText(source),
        );
      }
    }
    for (const helper of REVIEWED_KERNEL_WORKER_HELPERS) {
      expect(
        declared.get(helper),
        `${helper} must be exported from process-lifecycle.ts and take a CentralizedKernelWorker`,
      ).toBe("CentralizedKernelWorker");
    }
  });
});
