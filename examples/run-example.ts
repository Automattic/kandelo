/**
 * run-example.ts — Run any compiled .wasm example on the kernel.
 *
 * Uses NodeKernelHost which spawns the kernel in a dedicated worker_thread
 * for optimal syscall throughput.
 *
 * Usage:
 *   npx tsx examples/run-example.ts <name>
 *
 * Example:
 *   npx tsx examples/run-example.ts hello
 *   npx tsx examples/run-example.ts /path/to/test.wasm
 *   KERNEL_UID=1000 KERNEL_GID=1000 npx tsx examples/run-example.ts hello
 */

import { closeSync, existsSync, openSync, readFileSync, writeFileSync } from "fs";
import { resolve, dirname, isAbsolute } from "path";
import { NodeKernelHost } from "../host/src/node-kernel-host";
import { resolveBinary, tryResolveBinaries, withProgramIndexFreshness } from "../host/src/binary-resolver";
import { writeAllSync } from "./run-example-output";
import { assertPersistentFixtureUnchanged, inspectPersistentFixture } from "./run-example-persistence-verification";
import {
    resolveRunExampleBuiltinPrograms,
    type ResolvedBuiltinPrograms,
} from "./run-example-builtins";
import { isWithinRealDirectory } from "./run-example-paths";
import { prepareCheckedPersistentRunExampleRootfs, prepareDefaultRunExampleRootfs } from "./run-example-rootfs";
import {
    buildRunExampleGuestEnvironment,
    resolveRunExampleFilesystem,
} from "./run-example-vfs";

const repoRoot = resolve(dirname(new URL(import.meta.url).pathname), "..");

const MAX_CONFIGURABLE_CREDENTIAL = 0xfffffffe;

function parseKernelCredential(name: "KERNEL_UID" | "KERNEL_GID"): number | undefined {
    const raw = process.env[name];
    if (raw === undefined || raw === "") return undefined;

    // u32::MAX is the host/kernel protocol's "leave unchanged" sentinel. If
    // it were accepted here, a request for that ID would silently leave the
    // new process running as root.
    if (!/^[0-9]+$/.test(raw)) {
        throw new Error(
            `${name} must be a decimal integer from 0 to ${MAX_CONFIGURABLE_CREDENTIAL}`,
        );
    }
    const value = Number(raw);
    if (!Number.isSafeInteger(value) || value > MAX_CONFIGURABLE_CREDENTIAL) {
        throw new Error(
            `${name} must be a decimal integer from 0 to ${MAX_CONFIGURABLE_CREDENTIAL}`,
        );
    }
    return value;
}

interface OptionalBinary {
    readonly relPaths: readonly string[];
    readonly fallback?: string;
    readonly snapshotResolved?: boolean;
}

function optionalBinary(...relPaths: string[]): OptionalBinary {
    return { relPaths };
}

function snapshotOptionalBinaryWithFallback(
    fallback: string,
    ...relPaths: string[]
): OptionalBinary {
    return { relPaths, fallback, snapshotResolved: true };
}

// These declarations describe optional program sources without probing package
// state at module import time. resolveBuiltinPrograms() checks all package paths
// together after CLI input is validated.
const coreutilsWasm = optionalBinary("programs/coreutils/coreutils.wasm");
const dashWasm = optionalBinary("programs/dash.wasm");
const grepWasm = optionalBinary("programs/grep/grep.wasm");
const sedWasm = optionalBinary("programs/sed/sed.wasm");
const gitWasm = optionalBinary("programs/git/git.wasm");
const bcWasm = optionalBinary("programs/bc.wasm");
const fileWasm = optionalBinary("programs/file/file.wasm");
const lessWasm = optionalBinary("programs/less.wasm");
const m4Wasm = optionalBinary("programs/m4.wasm");
const makeWasm = optionalBinary("programs/make.wasm");
const tarWasm = optionalBinary("programs/tar.wasm");
const curlWasm = optionalBinary("programs/curl/curl.wasm");
const wgetWasm = optionalBinary("programs/wget.wasm");
const gzipWasm = optionalBinary("programs/gzip.wasm");
const bzip2Wasm = optionalBinary("programs/bzip2.wasm");
const xzWasm = optionalBinary("programs/xz.wasm");
const zstdWasm = optionalBinary("programs/zstd.wasm");
const zipWasm = optionalBinary("programs/zip.wasm");
const unzipWasm = optionalBinary("programs/unzip/unzip.wasm");
// The node package forwards the canonical SpiderMonkey runtime without a
// second build; the installed named command is supplied by node-browser-bundle.
const nodeWasm = optionalBinary("programs/node.wasm");
const lsofWasm = resolve(repoRoot, "examples/lsof.wasm");
const rubyWasm = optionalBinary("programs/ruby/ruby.wasm");
const vimWasm = optionalBinary("programs/vim.zip");
const gawkWasm = optionalBinary("programs/gawk.wasm");
const findWasm = optionalBinary("programs/findutils/find.wasm");
const xargsWasm = optionalBinary("programs/findutils/xargs.wasm");
const diffWasm = optionalBinary("programs/diffutils/diff.wasm");
const cmpWasm = optionalBinary("programs/diffutils/cmp.wasm");
const sdiffWasm = optionalBinary("programs/diffutils/sdiff.wasm");
const diff3Wasm = optionalBinary("programs/diffutils/diff3.wasm");
const perlWasm = optionalBinary("programs/perl/perl.wasm");
const nanoWasm = optionalBinary("programs/nano.wasm");
const tclshWasm = optionalBinary("programs/tcl.wasm");
const testfixtureBuild = resolve(
    repoRoot,
    "packages/registry/sqlite/bin/testfixture.wasm",
);
const testfixtureWasm = existsSync(testfixtureBuild) ? testfixtureBuild : null;
const mysqltestWasm = optionalBinary("programs/mariadb/mysqltest.wasm");
const echoWasm = snapshotOptionalBinaryWithFallback(
    resolve(repoRoot, "examples/echo.wasm"),
    "programs/echo.wasm",
);

// GNU coreutils multi-call binary supports all of these as argv[0]
const coreutilsNames = [
    "cat", "ls", "cp", "mv", "rm", "mkdir", "rmdir", "ln", "chmod", "chown",
    "head", "tail", "wc", "sort", "uniq", "tr", "cut", "paste", "tee",
    "true", "false", "yes", "env", "printenv", "printf", "expr", "test", "[",
    "basename", "dirname", "readlink", "realpath", "stat", "touch", "date",
    "sleep", "id", "whoami", "uname", "hostname", "pwd", "dd", "od", "md5sum",
    "sha256sum", "base64", "seq", "factor", "nproc", "du", "df",
];

// Static paths and optional package references share this command map. The
// package references become concrete paths or null after the batch lookup.
const builtinProgramSources: Record<string, string | OptionalBinary | null> = {
    "echo": echoWasm,
    "/bin/echo": echoWasm,
    "/usr/bin/echo": echoWasm,
    "sh": dashWasm,
    "/bin/sh": dashWasm,
    "dash": dashWasm,
    "/bin/dash": dashWasm,
    "grep": grepWasm,
    "/bin/grep": grepWasm,
    "/usr/bin/grep": grepWasm,
    "egrep": grepWasm,
    "/bin/egrep": grepWasm,
    "/usr/bin/egrep": grepWasm,
    "fgrep": grepWasm,
    "/bin/fgrep": grepWasm,
    "/usr/bin/fgrep": grepWasm,
    "sed": sedWasm,
    "/bin/sed": sedWasm,
    "/usr/bin/sed": sedWasm,
    "gencat": resolve(repoRoot, "examples/gencat.wasm"),
    "/bin/gencat": resolve(repoRoot, "examples/gencat.wasm"),
    "/usr/bin/gencat": resolve(repoRoot, "examples/gencat.wasm"),
    "git": gitWasm,
    "/usr/bin/git": gitWasm,
    "/bin/git": gitWasm,
    "bc": bcWasm,
    "/usr/bin/bc": bcWasm,
    "/bin/bc": bcWasm,
    "file": fileWasm,
    "/usr/bin/file": fileWasm,
    "/bin/file": fileWasm,
    "less": lessWasm,
    "/usr/bin/less": lessWasm,
    "/bin/less": lessWasm,
    "m4": m4Wasm,
    "/usr/bin/m4": m4Wasm,
    "/bin/m4": m4Wasm,
    "make": makeWasm,
    "/usr/bin/make": makeWasm,
    "/bin/make": makeWasm,
    "tar": tarWasm,
    "/usr/bin/tar": tarWasm,
    "/bin/tar": tarWasm,
    "curl": curlWasm,
    "/usr/bin/curl": curlWasm,
    "/bin/curl": curlWasm,
    "wget": wgetWasm,
    "/usr/bin/wget": wgetWasm,
    "/bin/wget": wgetWasm,
    "gzip": gzipWasm,
    "/usr/bin/gzip": gzipWasm,
    "/bin/gzip": gzipWasm,
    "gunzip": gzipWasm,
    "/usr/bin/gunzip": gzipWasm,
    "/bin/gunzip": gzipWasm,
    "zcat": gzipWasm,
    "/usr/bin/zcat": gzipWasm,
    "/bin/zcat": gzipWasm,
    "bzip2": bzip2Wasm,
    "/usr/bin/bzip2": bzip2Wasm,
    "/bin/bzip2": bzip2Wasm,
    "bunzip2": bzip2Wasm,
    "/usr/bin/bunzip2": bzip2Wasm,
    "/bin/bunzip2": bzip2Wasm,
    "bzcat": bzip2Wasm,
    "/usr/bin/bzcat": bzip2Wasm,
    "/bin/bzcat": bzip2Wasm,
    "xz": xzWasm,
    "/usr/bin/xz": xzWasm,
    "/bin/xz": xzWasm,
    "unxz": xzWasm,
    "/usr/bin/unxz": xzWasm,
    "/bin/unxz": xzWasm,
    "xzcat": xzWasm,
    "/usr/bin/xzcat": xzWasm,
    "/bin/xzcat": xzWasm,
    "lzma": xzWasm,
    "/usr/bin/lzma": xzWasm,
    "/bin/lzma": xzWasm,
    "unlzma": xzWasm,
    "/usr/bin/unlzma": xzWasm,
    "/bin/unlzma": xzWasm,
    "lzcat": xzWasm,
    "/usr/bin/lzcat": xzWasm,
    "/bin/lzcat": xzWasm,
    "zstd": zstdWasm,
    "/usr/bin/zstd": zstdWasm,
    "/bin/zstd": zstdWasm,
    "unzstd": zstdWasm,
    "/usr/bin/unzstd": zstdWasm,
    "/bin/unzstd": zstdWasm,
    "zstdcat": zstdWasm,
    "/usr/bin/zstdcat": zstdWasm,
    "/bin/zstdcat": zstdWasm,
    "zip": zipWasm,
    "/usr/bin/zip": zipWasm,
    "/bin/zip": zipWasm,
    "unzip": unzipWasm,
    "/usr/bin/unzip": unzipWasm,
    "/bin/unzip": unzipWasm,
    "zipinfo": unzipWasm,
    "/usr/bin/zipinfo": unzipWasm,
    "/bin/zipinfo": unzipWasm,
    "funzip": unzipWasm,
    "/usr/bin/funzip": unzipWasm,
    "/bin/funzip": unzipWasm,
    // Node.js-compatible runtime backed by SpiderMonkey.
    "node": nodeWasm,
    "/usr/bin/node": nodeWasm,
    "/bin/node": nodeWasm,
    "/usr/local/bin/node": nodeWasm,
    "lsof": lsofWasm,
    "/usr/bin/lsof": lsofWasm,
    "/bin/lsof": lsofWasm,
    "ruby": rubyWasm,
    "/usr/bin/ruby": rubyWasm,
    "/bin/ruby": rubyWasm,
    "vim": vimWasm,
    "/usr/bin/vim": vimWasm,
    "/bin/vim": vimWasm,
    "vi": vimWasm,
    "/usr/bin/vi": vimWasm,
    "/bin/vi": vimWasm,
    "gawk": gawkWasm,
    "/bin/gawk": gawkWasm,
    "/usr/bin/gawk": gawkWasm,
    "awk": gawkWasm,
    "/bin/awk": gawkWasm,
    "/usr/bin/awk": gawkWasm,
    "find": findWasm,
    "/bin/find": findWasm,
    "/usr/bin/find": findWasm,
    "xargs": xargsWasm,
    "/bin/xargs": xargsWasm,
    "/usr/bin/xargs": xargsWasm,
    "diff": diffWasm,
    "/bin/diff": diffWasm,
    "/usr/bin/diff": diffWasm,
    "cmp": cmpWasm,
    "/bin/cmp": cmpWasm,
    "/usr/bin/cmp": cmpWasm,
    "sdiff": sdiffWasm,
    "/bin/sdiff": sdiffWasm,
    "/usr/bin/sdiff": sdiffWasm,
    "diff3": diff3Wasm,
    "/bin/diff3": diff3Wasm,
    "/usr/bin/diff3": diff3Wasm,
    "perl": perlWasm,
    "/usr/bin/perl": perlWasm,
    "/bin/perl": perlWasm,
    "nano": nanoWasm,
    "/usr/bin/nano": nanoWasm,
    "/bin/nano": nanoWasm,
    "tclsh": tclshWasm,
    "tclsh8.6": tclshWasm,
    "/usr/bin/tclsh": tclshWasm,
    "/usr/bin/tclsh8.6": tclshWasm,
    "/bin/tclsh": tclshWasm,
    "/bin/tclsh8.6": tclshWasm,
    "testfixture": testfixtureWasm,
    "/usr/bin/testfixture": testfixtureWasm,
    "/bin/testfixture": testfixtureWasm,
    "mysqltest": mysqltestWasm,
    "/usr/bin/mysqltest": mysqltestWasm,
    "/bin/mysqltest": mysqltestWasm,
};

// Add coreutils mappings for all known tool names
for (const name of coreutilsNames) {
    builtinProgramSources[name] = coreutilsWasm;
    builtinProgramSources[`/bin/${name}`] = coreutilsWasm;
    builtinProgramSources[`/usr/bin/${name}`] = coreutilsWasm;
}

function resolveBuiltinPrograms(): ResolvedBuiltinPrograms {
    const references = Array.from(new Set(
        Object.values(builtinProgramSources).filter(
            (source): source is OptionalBinary =>
                typeof source === "object" && source !== null,
        ),
    ));
    const relPaths = references.flatMap((reference) => reference.relPaths);

    // A source checkout must prove that its package projection is current
    // before using any cached artifact. Checking this independent optional set
    // as one batch preserves that boundary without paying once per command.
    const resolvedPaths = tryResolveBinaries(relPaths);
    const resolvedByPath = new Map(
        relPaths.map((relPath, index) => [relPath, resolvedPaths[index]]),
    );
    const resolvedByReference = new Map(references.map((reference) => {
        const resolved = reference.relPaths
            .map((relPath) => resolvedByPath.get(relPath) ?? null)
            .find((path) => path !== null);
        return [
            reference,
            {
                path: resolved ?? reference.fallback ?? null,
                snapshot: reference.snapshotResolved === true
                    || (resolved === undefined && reference.fallback !== undefined),
            },
        ] as const;
    }));

    const programs: Record<string, string | null> = {};
    const snapshotNames = new Set<string>();
    for (const [name, source] of Object.entries(builtinProgramSources)) {
        if (typeof source === "object" && source !== null) {
            const resolved = resolvedByReference.get(source);
            programs[name] = resolved?.path ?? null;
            if (resolved?.snapshot) snapshotNames.add(name);
        } else {
            programs[name] = source;
            if (source !== null) snapshotNames.add(name);
        }
    }
    return { programs, snapshotNames };
}

function loadBytes(path: string): ArrayBuffer {
    const buf = readFileSync(path);
    return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function main() {
    const name = process.argv[2];
    if (!name) {
        console.error("Usage: npx tsx examples/run-example.ts <name>");
        process.exit(1);
    }
    const uid = parseKernelCredential("KERNEL_UID");
    const gid = parseKernelCredential("KERNEL_GID");
    const runnerFilesystem = resolveRunExampleFilesystem(
        process.env,
        process.cwd(),
    );
    const resolvedBuiltins = resolveRunExampleBuiltinPrograms(
        process.env,
        resolveBuiltinPrograms,
    );
    const builtinPrograms = resolvedBuiltins.programs;
    let programPath: string;
    if (name.endsWith(".wasm") || (isAbsolute(name) && existsSync(name))) {
        // WHY: cross-built programs for a target without an executable
        // suffix are still Wasm modules (FFmpeg's FATE runs `…/ffmpeg`
        // through --target-exec); an explicit absolute path is unambiguous.
        programPath = resolve(name);
    } else if (builtinPrograms[name]) {
        programPath = builtinPrograms[name]!;
    } else {
        programPath = resolve(`examples/${name}.wasm`);
    }
    // WHY: an isolated value-copy launch and any exact self-exec alias must
    // observe one immutable program generation. Read once before worker init;
    // later source replacement cannot silently change the executable.
    const initialProgramBytes = runnerFilesystem.guestProgram === undefined
        ? loadBytes(programPath)
        : undefined;

    // Git system config via environment (Node.js VFS is the host filesystem,
    // so we can't write /etc/gitconfig; use GIT_CONFIG_COUNT instead).
    const gitConfigEntries: [string, string][] = [
        ["gc.auto", "0"],
        ["maintenance.auto", "false"],
        ["core.pager", "cat"],
        ["user.name", "Maker"],
        ["user.email", "maker@wasm.local"],
        ["init.defaultBranch", "main"],
    ];
    const gitEnv: string[] = [
        "GIT_CONFIG_NOSYSTEM=1",
        `GIT_CONFIG_COUNT=${gitConfigEntries.length}`,
        ...gitConfigEntries.flatMap(([key, val], i) => [
            `GIT_CONFIG_KEY_${i}=${key}`,
            `GIT_CONFIG_VALUE_${i}=${val}`,
        ]),
    ];

    // When stdin is not a terminal (piped or redirected), read all piped
    // data and set it as finite stdin so reads get the data then EOF.
    let stdinData: Uint8Array | undefined;
    if (!process.stdin.isTTY) {
        const chunks: Buffer[] = [];
        for await (const chunk of process.stdin) {
            chunks.push(chunk);
        }
        stdinData = new Uint8Array(Buffer.concat(chunks));
    }

    // Conformance runners need guest fd 1 and fd 2 in one ordered stream while
    // keeping host-runtime diagnostics out of expectation comparisons. The
    // explicit file sink preserves callback order without changing the normal
    // CLI behavior or hiding worker diagnostics from the outer process streams.
    const guestOutputPath = process.env.KANDELO_GUEST_OUTPUT_FILE;
    const guestOutputFd = guestOutputPath ? openSync(guestOutputPath, "w") : null;
    const writeGuestOutput = (fallback: NodeJS.WriteStream, data: Uint8Array): void => {
        if (guestOutputFd === null) {
            fallback.write(data);
        } else {
            writeAllSync(guestOutputFd, data);
        }
    };

    let host: NodeKernelHost | undefined;
    let status = 1;
    try {
        const setupErrorFile = process.env.KANDELO_RUNNER_SETUP_ERROR_FILE;
        let rootfs: ReturnType<typeof prepareDefaultRunExampleRootfs> | undefined;
        let kernelWasm: ArrayBuffer;
        try {
            // The rootfs, its lazy members, and the kernel belong to one
            // validated program projection. Reuse that validation for setup.
            ({ rootfs, kernelWasm } = withProgramIndexFreshness(() => ({
                rootfs: runnerFilesystem.isolated ? prepareDefaultRunExampleRootfs() : undefined,
                kernelWasm: loadBytes(resolveBinary("kernel.wasm")),
            })));
        } catch (error) {
            // Only this host-side stage can write a setup result. Guest exit
            // codes and diagnostics retain their ordinary test meanings.
            if (setupErrorFile) {
                writeFileSync(setupErrorFile, String(error) + "\n" +
                    "Run ./run.sh setup --all and scripts/dev-shell.sh bash scripts/build-rootfs.sh.\n");
            }
            throw error;
        }
        const persistentImage = runnerFilesystem.persistentFixtureRoot === undefined
            ? undefined
            : await prepareCheckedPersistentRunExampleRootfs(
                rootfs!.rootfsImage,
                runnerFilesystem.persistentFixtureRoot,
                runnerFilesystem.experimentalResizablePersistencePath! + ".base",
                runnerFilesystem.persistentImageIntegrityPolicy!,
            );
        host = new NodeKernelHost({
            maxWorkers: 4,
            // Exec authority stays in the image; local bytes only supply
            // its declared lazy transport.
            ...(persistentImage ?? { rootfsImage: rootfs?.rootfsImage ?? runnerFilesystem.rootfsImage }),
            experimentalResizablePersistencePath: runnerFilesystem.experimentalResizablePersistencePath,
            rootfsLazyUrlBase: persistentImage === undefined ? undefined : rootfs?.rootfsLazyUrlBase,
            rootfsLazyAssets: persistentImage === undefined ? undefined : rootfs?.rootfsLazyAssets,
            ...(runnerFilesystem.rootfsMountSpec === undefined
                ? {}
                : { rootfsMountSpec: runnerFilesystem.rootfsMountSpec }),
            sessionSeedTrees: runnerFilesystem.sessionSeedTrees,
            ...(runnerNetwork() === "offline-egress"
                ? { offlineEgressLink: true }
                : {}),
            onStdout: (_pid, data) => writeGuestOutput(process.stdout, data),
            onStderr: (_pid, data) => writeGuestOutput(process.stderr, data),
        });

        await host.init(kernelWasm);

        const processArgv = [
            runnerFilesystem.guestProgram ?? programPath,
            ...process.argv.slice(3),
        ];
        const timeoutMs = parseInt(process.env.TIMEOUT || "30000", 10);
        const spawnOptions = {
            env: [
                ...buildRunExampleGuestEnvironment(
                    process.env,
                    runnerFilesystem.guestCwd,
                    runnerFilesystem.isolated,
                    process.env.KERNEL_PATH ?? "/usr/local/bin:/usr/bin:/bin",
                    uid !== undefined && uid !== 0 ? "/home/maker" : "/root",
                    runnerFilesystem.persistentFixtureRoot === undefined
                        ? "/tmp"
                        : runnerFilesystem.guestCwd,
                ),
                ...gitEnv,
            ],
            cwd: runnerFilesystem.guestCwd,
            uid,
            gid,
            stdin: stdinData,
        };
        const exitPromise = runnerFilesystem.guestProgram === undefined
            ? host.spawn(initialProgramBytes!, processArgv, spawnOptions)
            : host.spawnFromVfs(
                runnerFilesystem.guestProgram,
                processArgv,
                spawnOptions,
            ).then(({ exit }) => exit);
        // On the watchdog, exit 124 as timeout(1) does: the conformance
        // runners tell a time-out from a failure by that status, and a
        // runner's TEST_TIMEOUT arrives here as TIMEOUT, so this watchdog,
        // not the runner's outer kill, is usually the one that fires.
        const timedOut = Symbol("timed out");
        const timeoutPromise = new Promise<typeof timedOut>((resolve) => {
            setTimeout(() => resolve(timedOut), timeoutMs);
        });

        const outcome = await Promise.race([exitPromise, timeoutPromise]);
        if (outcome === timedOut) {
            console.error(`Process timed out after ${timeoutMs} ms`);
            status = 124;
        } else {
            status = outcome;
        }
        if (runnerFilesystem.verifyPersistenceReopen && outcome !== timedOut) {
            try {
                if (persistentImage === undefined || runnerFilesystem.experimentalResizablePersistencePath === undefined) {
                    throw new Error("persistent runner reboot requires a composed image and journal");
                }
                const fixtureBeforeReboot = await inspectPersistentFixture(host);
                await host.destroy();
                const shutdownFailure = host.getPersistenceShutdownFailure();
                host = undefined;
                if (shutdownFailure !== null) {
                    throw new Error(`persistent runner shutdown sync failed: ${shutdownFailure}`);
                }
                const reopened = new NodeKernelHost({
                    maxWorkers: 4,
                    ...persistentImage,
                    rootfsLazyUrlBase: rootfs?.rootfsLazyUrlBase,
                    rootfsLazyAssets: rootfs?.rootfsLazyAssets,
                    experimentalResizablePersistencePath: runnerFilesystem.experimentalResizablePersistencePath,
                    requireExistingRootfsPersistence: true,
                });
                try {
                    await reopened.init();
                    assertPersistentFixtureUnchanged(fixtureBeforeReboot, await inspectPersistentFixture(reopened));
                } finally {
                    await reopened.destroy();
                }
            } catch (error) {
                console.error("persistent runner verification failed:", error);
                status = 125;
            }
        }
    } finally {
        await host?.destroy().catch(() => {});
        if (guestOutputFd !== null) closeSync(guestOutputFd);
    }

    process.exit(status);
}

main().catch((e) => {
    console.error(e);
    process.exit(1);
});

/**
 * The machine's network, from `KANDELO_RUNNER_NETWORK`. Unset is a
 * loopback-only machine. `offline-egress` is the machine the browser host
 * boots (eth0 behind the internet egress gateway) with nothing behind the
 * gateway, so the conformance runners observe the browser's machine without
 * ever reaching the host's network.
 */
function runnerNetwork(): "loopback" | "offline-egress" {
    const value = process.env.KANDELO_RUNNER_NETWORK;
    if (value === undefined || value === "") return "loopback";
    if (value === "offline-egress") return value;
    throw new Error('KANDELO_RUNNER_NETWORK must be unset or "offline-egress"');
}
