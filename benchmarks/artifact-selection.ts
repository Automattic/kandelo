import {
  tryResolveBinary,
} from "../host/src/shared/binary-resolver.js";
import {
  resolveRootfsArtifact,
  type ResolvedRootfsArtifact,
} from "../host/src/owner/node/computer.js";

import { SYSCALL_IO_PROGRAMS } from "./syscall-io-programs.js";

export interface BenchmarkRuntimeArtifactSelection {
  logicalPath: string;
  selectedPath: string | null;
  resolverRequest?: string;
  resolverSelectedPath?: string | null;
  error?: string;
}

export interface BenchmarkRuntimeArtifactSelections {
  kernel: BenchmarkRuntimeArtifactSelection;
  rootfs?: BenchmarkRuntimeArtifactSelection;
}

export interface BenchmarkStaticArtifactSelection {
  path: string;
  suites: string[];
  hosts?: Array<"node" | "browser">;
  /** The browser page loads it only for its own suites, not at module load. */
  browserOnDemand?: boolean;
}

export const BENCHMARK_STATIC_ARTIFACTS: BenchmarkStaticArtifactSelection[] = [
  ...SYSCALL_IO_PROGRAMS.map((name) => ({
    path: `benchmarks/wasm/${name}.wasm`,
    suites: ["syscall-io"],
  })),
  {
    path: "benchmarks/wasm/stdin-throughput.wasm",
    suites: ["stdin-throughput"],
  },
  {
    path: "benchmarks/wasm/input-delivery.wasm",
    suites: ["input-delivery"],
  },
  {
    path: "benchmarks/wasm/hello.wasm",
    suites: ["process-lifecycle", "spawn-scratch"],
  },
  {
    path: "benchmarks/wasm/fork-bench.wasm",
    suites: ["process-lifecycle"],
  },
  {
    path: "benchmarks/wasm/exec-bench.wasm",
    suites: ["process-lifecycle"],
    hosts: ["node"],
  },
  {
    path: "benchmarks/wasm/clone-bench.wasm",
    suites: ["process-lifecycle"],
  },
  {
    path: "benchmarks/wasm/spawn-bench.wasm",
    suites: ["spawn-scratch"],
  },
  {
    // WHY on demand: it needs the Go toolchain, which the C suites do not.
    path: "benchmarks/wasm/go-bench.wasm",
    suites: ["go-runtime"],
    browserOnDemand: true,
  },
];

export const RUNNABLE_BENCHMARK_SUITES = [
  "syscall-io",
  "stdin-throughput",
  "input-delivery",
  "process-lifecycle",
  "spawn-scratch",
  "go-runtime",
  "wordpress",
  "mariadb-aria",
  "mariadb-aria-64",
  "mariadb-innodb",
  "mariadb-innodb-64",
];

type OptionalResolver = (request: string) => string | null;

export function benchmarkInputEvidenceFlags(options: {
  host: "node" | "browser";
  suiteFilter?: string;
  suites: string[];
  hosts?: ReadonlyArray<"node" | "browser">;
}): { required: boolean; used: boolean } {
  const hosts = options.hosts ?? ["node", "browser"];
  const used = hosts.includes(options.host) && (
    options.suiteFilter === undefined || options.suites.includes(options.suiteFilter)
  );
  return { required: used, used };
}

export function benchmarkStaticArtifactEvidenceFlags(options: {
  host: "node" | "browser";
  suiteFilter?: string;
  artifact: BenchmarkStaticArtifactSelection;
}): { required: boolean; used: boolean } {
  return benchmarkInputEvidenceFlags({
    host: options.host,
    suiteFilter: options.suiteFilter,
    // The browser benchmark page imports every other browser-compatible micro
    // Wasm URL at module load, before a suite is selected. Node loads by suite.
    suites: options.host === "browser" && !options.artifact.browserOnDemand
      ? RUNNABLE_BENCHMARK_SUITES
      : options.artifact.suites,
    hosts: options.artifact.hosts,
  });
}

export function benchmarkRuntimeArtifactEvidenceFlags(options: {
  host: "node" | "browser";
  suiteFilter?: string;
  artifactName: string;
}): { required: boolean; used: boolean } {
  const isRootfs = options.artifactName === "rootfs";
  return benchmarkInputEvidenceFlags({
    host: options.host,
    suiteFilter: options.suiteFilter,
    // The dedicated spawn-scratch suite supplies both executables and opts out
    // of the default rootfs. The established process-lifecycle metrics retain
    // their normal default-rootfs prerequisite and timing semantics.
    suites: isRootfs
      ? ["syscall-io", "process-lifecycle"]
      : RUNNABLE_BENCHMARK_SUITES,
    ...(isRootfs ? { hosts: ["node" as const] } : {}),
  });
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function selectNodeBenchmarkRuntimeArtifacts(
  options: {
    resolveOptional?: OptionalResolver;
    resolveRootfs?: () => ResolvedRootfsArtifact;
    includeRootfs?: boolean;
  } = {},
): BenchmarkRuntimeArtifactSelections {
  const resolveOptional = options.resolveOptional ?? tryResolveBinary;
  const resolveRootfs = options.resolveRootfs ?? resolveRootfsArtifact;
  const kernelPath = resolveOptional("kernel.wasm");

  let rootfs: BenchmarkRuntimeArtifactSelection | undefined;
  if (options.includeRootfs !== false) {
    try {
      const resolved = resolveRootfs();
      rootfs = {
        logicalPath: "rootfs.kandelo-disk",
        selectedPath: resolved.selectedPath,
        resolverRequest: resolved.resolverRequest,
        resolverSelectedPath: resolved.selectedPath,
      };
    } catch (error) {
      rootfs = {
        logicalPath: "rootfs.kandelo-disk",
        selectedPath: null,
        resolverRequest: "rootfs.kandelo-disk -> programs/rootfs.kandelo-disk",
        error: errorMessage(error),
      };
    }
  }

  return {
    kernel: {
      logicalPath: "kernel.wasm",
      selectedPath: kernelPath,
      resolverRequest: "kernel.wasm",
      resolverSelectedPath: kernelPath,
      ...(!kernelPath
        ? { error: "tryResolveBinary(\"kernel.wasm\") returned no usable artifact" }
        : {}),
    },
    ...(rootfs ? { rootfs } : {}),
  };
}

export function selectBrowserBenchmarkRuntimeArtifacts(options: {
  resolveOptional?: OptionalResolver;
} = {}): BenchmarkRuntimeArtifactSelections {
  const resolveOptional = options.resolveOptional ?? tryResolveBinary;
  const kernelPath = resolveOptional("kernel.wasm");

  return {
    kernel: {
      logicalPath: "@kernel-wasm",
      selectedPath: kernelPath,
      resolverRequest: "kernel.wasm",
      resolverSelectedPath: kernelPath,
      ...(!kernelPath
        ? { error: "tryResolveBinary(\"kernel.wasm\") returned no usable artifact" }
        : {}),
    },
  };
}
