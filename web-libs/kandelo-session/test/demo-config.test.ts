import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot } from "../../../host/src/binary-resolver";
import { TRACKED_DEMO_CONFIG_SOURCES } from "../../../images/vfs/scripts/tracked-demo-config";
import {
  MAX_KANDELO_DEMO_CONFIG_BYTES,
  MAX_REQUESTED_MEMORY_PAGES,
  MAX_REQUESTED_TOTAL_PROCESS_MEMORY_BYTES,
  RETIRED_MAX_WORKERS_REQUEST,
  parseKandeloDemoConfig,
  validateKandeloDemoConfig,
  resolveDemoWeb,
  resolveDemoIdentity,
  resolveDefaultProfileId,
  resolveDemoRuntime,
  resolveDemoInit,
  resolveDemoDisplay,
  resolveDemoPresentation,
  resolveDemoExchange,
  resolveDemoRequires,
  RETIRED_RUNTIME_FEATURE,
  type KandeloDemoConfig,
} from "../src/demo-config";

function withProfile(profile: Record<string, unknown>): KandeloDemoConfig {
  return { version: 1, profiles: { m: profile } } as unknown as KandeloDemoConfig;
}

describe("requires", () => {
  it("accepts resolver package names and resolves them", () => {
    const config = withProfile({ requires: ["fbdoom", "sdl2-demo", "love"] });
    expect(() => validateKandeloDemoConfig(config)).not.toThrow();
    expect(resolveDemoRequires(config, "m")).toEqual(["fbdoom", "sdl2-demo", "love"]);
  });

  it("resolves an absent list as no requirements", () => {
    expect(resolveDemoRequires(withProfile({}), "m")).toEqual([]);
  });

  it("rejects a non-array", () => {
    expect(() => validateKandeloDemoConfig(withProfile({ requires: "fbdoom" })))
      .toThrow(/profiles\.m\.requires must be an array/);
  });

  it("rejects something that is not a package name", () => {
    expect(() => validateKandeloDemoConfig(withProfile({ requires: ["fbdoom@local"] })))
      .toThrow(/profiles\.m\.requires\[0\] must be a package name/);
  });

  it("rejects duplicates", () => {
    expect(() => validateKandeloDemoConfig(withProfile({ requires: ["ffmpeg", "ffmpeg"] })))
      .toThrow(/profiles\.m\.requires lists ffmpeg twice/);
  });

  it("rejects requires at the top level", () => {
    expect(() => validateKandeloDemoConfig({ version: 1, requires: ["x"] } as unknown as KandeloDemoConfig))
      .toThrow(/requires at the top level/);
  });
});

describe("runtime block", () => {
  it("accepts a well-formed runtime block", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: {
        memoryGroup: { name: "display", memory: "512M", gpu: true },
        features: ["kms", "evdev-input"],
        requests: { memoryPages: 4096, totalProcessMemoryBytes: 3 * 1024 ** 3 },
      },
    }))).not.toThrow();
  });

  it("rejects an unknown feature", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { features: ["teleport"] },
    }))).toThrow(/profiles\.m\.runtime\.features\[0\] must be one of/);
  });

  // Deleted with its last consumer: it had no reader anywhere and only ever
  // rendered as a capability badge in a pane that no longer exists.
  it("rejects the removed js-workers feature", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { features: ["js-workers"] },
    }))).toThrow(/profiles\.m\.runtime\.features\[0\] must be one of/);
  });

  it("rejects duplicate features", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { features: ["kms", "kms"] },
    }))).toThrow(/must not contain duplicate features/);
  });

  // Ruling M9: an image that declares a feature the Rust GPU switch
  // retired is refused by name, not ignored.
  it("retired_runtime_features_are_refused", () => {
    for (const name of ["kgpu-display", "kms-gl-scanout"]) {
      const refusal = () => validateKandeloDemoConfig(withProfile({
        runtime: { memoryGroup: { name: "display", memory: "512M", gpu: true }, features: ["kms", name] },
      }));
      expect(refusal).toThrow(RETIRED_RUNTIME_FEATURE(name));
      expect(refusal).toThrow(/profiles\.m\.runtime\.features\[1\]: runtime feature/);
    }
    expect(RETIRED_RUNTIME_FEATURE("kms-gl-scanout")).toBe(
      "runtime feature `kms-gl-scanout` was retired by the Rust GPU switch; KMS displays always present through kgpu");
  });

  // Every KMS program links the kgpu driver, which serves only members of
  // the memory group the GPU serves, so a `kms` profile must declare one.
  it("requires a memory group the GPU serves for kms", () => {
    for (const memoryGroup of [undefined, { name: "display", memory: "512M" }, { name: "display", memory: "512M", gpu: false }]) {
      expect(() => validateKandeloDemoConfig(withProfile({
        runtime: { ...(memoryGroup === undefined ? {} : { memoryGroup }), features: ["kms"] },
      }))).toThrow(/profiles\.m\.runtime\.features: "kms" requires profiles\.m\.runtime\.memoryGroup with "gpu": true/);
    }
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { memoryGroup: { name: "display", memory: "512M", gpu: true }, features: ["kms", "evdev-input"] },
    }))).not.toThrow();
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { features: ["framebuffer"] },
    }))).not.toThrow();
  });

  // The kernel's group-name rule and the size grammar of `kandelo-memgroup
  // --memory`: a profile that breaks either is refused when the image is
  // read, not when its first grouped program starts.
  describe("memoryGroup", () => {
    const group = (memoryGroup: unknown) => () => validateKandeloDemoConfig(withProfile({ runtime: { memoryGroup } }));

    it("accepts a group without the kms feature, with or without the GPU", () => {
      expect(group({ name: "build", memory: "64M" })).not.toThrow();
      expect(group({ name: "build-2.x_y", memory: "131072", gpu: false })).not.toThrow();
      expect(group({ name: "a".repeat(31), memory: "4G", gpu: true })).not.toThrow();
      expect(resolveDemoRuntime(withProfile({ runtime: { memoryGroup: { name: "build", memory: "128K" } } }), "m"))
        .toEqual({ features: [], requests: {}, memoryGroup: { name: "build", memory: "128K" } });
    });

    it("rejects a name the kernel would refuse", () => {
      for (const name of ["", "a".repeat(32), "12", ".hidden", "-flag", "a b", "a/b", 7, undefined]) {
        expect(group({ name, memory: "64M" }), String(name)).toThrow(/profiles\.m\.runtime\.memoryGroup\.name must be 1 to 31 of/);
      }
    });

    it("rejects a size the utility would refuse", () => {
      for (const memory of ["", "0", "0M", "064M", "M", "1.5G", "-1", "12T", "1 M", "64m", "64MiB", 512, undefined]) {
        expect(group({ name: "display", memory }), String(memory)).toThrow(/profiles\.m\.runtime\.memoryGroup\.memory must be a size such as 512M/);
      }
    });

    it("rejects a gpu flag that is not a boolean, unknown keys and a group that is not an object", () => {
      expect(group({ name: "display", memory: "64M", gpu: "yes" })).toThrow(/memoryGroup\.gpu must be a boolean/);
      expect(group({ name: "display", memory: "64M", processes: 8, mode: "700" }))
        .toThrow(/profiles\.m\.runtime\.memoryGroup must declare only name, memory and gpu, but declares: mode, processes/);
      for (const value of ["display", true, null, []]) expect(group(value)).toThrow(/memoryGroup must be an object/);
    });

    // The option this replaces is refused by name, with its replacement.
    it("rejects a leftover executionBackend and names the replacement", () => {
      for (const executionBackend of ["memory-group", "ordinary"]) {
        expect(() => validateKandeloDemoConfig(withProfile({ runtime: { executionBackend, features: [] } })))
          .toThrow(/profiles\.m\.runtime\.executionBackend is no longer supported; declare the machine's memory group as profiles\.m\.runtime\.memoryGroup/);
      }
    });
  });

  // The paste gesture rides on the DOM input source; without one the image
  // would claim a clipboard the host never wires up.
  it("rejects clipboard without evdev-input", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { memoryGroup: { name: "display", memory: "512M", gpu: true }, features: ["kms", "clipboard"] },
    }))).toThrow(/"clipboard" requires "evdev-input"/);
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { memoryGroup: { name: "display", memory: "512M", gpu: true }, features: ["kms", "evdev-input", "clipboard"] },
    }))).not.toThrow();
  });

  // Review Focus 1: an untrusted image must not get to ask for 128 GiB.
  it("rejects an absurd memoryPages request", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { memoryPages: 2147483647 } },
    }))).toThrow(
      new RegExp(`memoryPages exceeds the ${MAX_REQUESTED_MEMORY_PAGES}-page ceiling`),
    );
  });

  it("rejects an absurd totalProcessMemoryBytes request", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { totalProcessMemoryBytes: MAX_REQUESTED_TOTAL_PROCESS_MEMORY_BYTES + 1 } },
    }))).toThrow(/totalProcessMemoryBytes exceeds the/);
  });

  it("accepts a totalProcessMemoryBytes request at the ceiling", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { totalProcessMemoryBytes: MAX_REQUESTED_TOTAL_PROCESS_MEMORY_BYTES } },
    }))).not.toThrow();
  });

  // maxWorkers limited no workers; it only sized the total process memory.
  // An image that still declares it must learn the replacement, not have
  // the request silently ignored.
  it("rejects the retired maxWorkers request and names its replacement", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { maxWorkers: 12 } },
    }))).toThrow(`profiles.m.runtime.requests.${RETIRED_MAX_WORKERS_REQUEST}`);
  });

  it("rejects a non-integer memoryPages request", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { memoryPages: 4096.5 } },
    }))).toThrow(/memoryPages must be a positive integer/);
  });

  it("rejects a zero or negative request", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      runtime: { requests: { totalProcessMemoryBytes: 0 } },
    }))).toThrow(/totalProcessMemoryBytes must be a positive integer/);
  });

  // `network` was descriptive only — it gated no socket syscall — and a
  // field that READS like a sandbox control is a trap once third-party
  // images declare it. An image declaring it now gets the normalized block
  // without it, rather than a promise nothing keeps.
  it("carries no network flag through normalization", () => {
    const config = withProfile({ runtime: { network: true } });
    validateKandeloDemoConfig(config);
    expect(resolveDemoRuntime(config, "m")).toEqual({
      features: [],
      requests: {},
    });
  });
});

describe("init and web blocks", () => {
  it("accepts a service machine", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { target: "nginx" },
      web: { requiredPorts: [8080], probeHttp: true, probePath: "/wp-admin/" },
    }))).not.toThrow();
  });

  it("rejects an empty init target", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { target: "" },
    }))).toThrow(/profiles\.m\.init\.target must be a non-empty string/);
  });

  it("rejects an init target that is not a bare service name", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { target: "../../sbin/sh" },
    }))).toThrow(/profiles\.m\.init\.target must be a bare service name/);
  });

  // A machine can boot a program from the image directly as pid 1 instead
  // of naming a dinit target — e.g. ruby-todo, which deliberately ships no
  // dinit tree at all (see images/vfs/products/browser-ruby-todo.toml).
  it("accepts a direct-program init with no dinit tree", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: {
        program: "/usr/bin/ruby",
        args: ["/usr/share/kandelo/ruby-todo/server.rb"],
        cwd: "/var/lib/todo",
        uid: 1000,
        gid: 1000,
      },
      web: { requiredPorts: [8080] },
    }))).not.toThrow();
  });

  it("resolves a direct-program init, defaulting args to an empty array", () => {
    expect(resolveDemoInit(withProfile({
      init: { program: "/usr/bin/ruby", uid: 1000, gid: 1000 },
    }), "m")).toEqual({
      program: "/usr/bin/ruby",
      args: [],
      uid: 1000,
      gid: 1000,
    });
  });

  // A default of 0 would hand root to any third-party image that picks this
  // shape, and a default of 1000 would invent an account convention the
  // image may not share. The privilege pid 1 runs with is stated, or the
  // file is rejected.
  it.each(["uid", "gid"])("requires init.%s on a direct-program init", (field) => {
    const init: Record<string, unknown> = {
      program: "/usr/bin/ruby",
      uid: 1000,
      gid: 1000,
    };
    delete init[field];
    expect(() => validateKandeloDemoConfig(withProfile({ init }))).toThrow(
      new RegExp(`profiles\\.m\\.init\\.${field} must be a non-negative integer`),
    );
  });

  it.each([-1, 1.5, "1000", null])(
    "rejects a non-integer init uid: %s",
    (uid: unknown) => {
      expect(() => validateKandeloDemoConfig(withProfile({
        init: { program: "/usr/bin/ruby", uid, gid: 1000 },
      }))).toThrow(/profiles\.m\.init\.uid must be a non-negative integer/);
    },
  );

  it("accepts uid 0 when the image says so explicitly", () => {
    expect(resolveDemoInit(withProfile({
      init: { program: "/sbin/myinit", uid: 0, gid: 0 },
    }), "m")).toEqual({ program: "/sbin/myinit", args: [], uid: 0, gid: 0 });
  });

  it("rejects a non-absolute init program", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { program: "usr/bin/ruby", uid: 0, gid: 0 },
    }))).toThrow(/profiles\.m\.init\.program must be absolute/);
  });

  it("rejects a traversal in an init program path", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { program: "/usr/bin/../../etc/passwd", uid: 0, gid: 0 },
    }))).toThrow(/profiles\.m\.init\.program must be a normalized file path/);
  });

  it("rejects a non-absolute init cwd", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { program: "/usr/bin/ruby", cwd: "var/lib/todo", uid: 0, gid: 0 },
    }))).toThrow(/profiles\.m\.init\.cwd must be absolute/);
  });

  // The third "what runs" shape: a command for the machine's login shell,
  // which used to live one block away as presentation.autoCommand.
  it("accepts a shell-command init", () => {
    expect(resolveDemoInit(withProfile({
      init: { shellCommand: "/usr/bin/fbdoom -iwad /doom1.wad" },
    }), "m")).toEqual({
      shellCommand: "/usr/bin/fbdoom -iwad /doom1.wad",
    });
  });

  it("rejects an empty shell command", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { shellCommand: "" },
    }))).toThrow(/profiles\.m\.init\.shellCommand must be a non-empty string/);
  });

  it("rejects an unbounded shell command", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      init: { shellCommand: "x".repeat(4097) },
    }))).toThrow(
      /profiles\.m\.init\.shellCommand must be at most 4096 characters/,
    );
  });

  // Exclusivity is now STRUCTURAL: all three "what runs" shapes are arms of
  // one union, so no cross-block rule is needed to keep them apart.
  it.each([
    [{ target: "nginx", program: "/usr/bin/ruby" }, /target and program/],
    [
      { target: "nginx", shellCommand: "echo hi" },
      /target and shellCommand/,
    ],
    [
      { program: "/usr/bin/ruby", shellCommand: "echo hi" },
      /program and shellCommand/,
    ],
  ])("rejects an init declaring two shapes: %j", (init, message) => {
    expect(() => validateKandeloDemoConfig(withProfile({ init })))
      .toThrow(message as RegExp);
  });

  it("rejects an out-of-range port", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [70000] },
    }))).toThrow(/profiles\.m\.web\.requiredPorts\[0\] must be a TCP port/);
  });

  it("rejects an empty requiredPorts list", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [] },
    }))).toThrow(/profiles\.m\.web\.requiredPorts must be a non-empty array/);
  });

  it("rejects a relative probePath", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [8080], probePath: "wp-admin" },
    }))).toThrow(/profiles\.m\.web\.probePath must be absolute/);
  });

  // Review finding: previewUrlForPath resolves probePath against the page
  // origin, and "//evil.example" is a protocol-relative URL, not a path.
  it("rejects a protocol-relative probePath", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [8080], probePath: "//evil.example/x" },
    }))).toThrow(/must not start with "\/\/"/);
  });

  it.each([
    "/ready?x=1",
    "/ready#frag",
    "/ready\\x",
    "/ready\0x",
  ])("rejects a probePath containing a URL metacharacter: %j", (probePath: string) => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [8080], probePath },
    }))).toThrow(/must be a plain path/);
  });

  it("rejects an over-long probePath", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: [8080], probePath: `/${"a".repeat(512)}` },
    }))).toThrow(/probePath must be at most 512 characters/);
  });

  it("rejects an unbounded requiredPorts list", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      web: { requiredPorts: Array.from({ length: 65 }, (_, i) => i + 1) },
    }))).toThrow(/requiredPorts must list at most 64 ports/);
  });

  it("defaults probeHttp to true", () => {
    const config = withProfile({ web: { requiredPorts: [8080] } });
    validateKandeloDemoConfig(config);
    expect(resolveDemoWeb(config, "m")).toEqual({
      requiredPorts: [8080],
      probeHttp: true,
    });
  });
});

describe("identity, display, and defaultProfile", () => {
  it("accepts a complete identity block", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      identity: {
        title: "fbDOOM",
        summary: "DOOM on /dev/fb0 with OSS audio through /dev/dsp.",
        accent: "#b5301c",
        glyph: "D",
        packages: ["fbdoom@local", "doom-shareware@local"],
      },
    }))).not.toThrow();
  });

  // `base` is gone: nothing verified the declared string, real ABI
  // compatibility is the binaries' own `__abi_version` check, and the app
  // computes the reference itself. An image that still declares one is
  // simply carrying an unknown key, not restating the ABI.
  it("drops a declared identity base", () => {
    const config = withProfile({
      identity: {
        title: "T",
        summary: "S",
        accent: "#b5301c",
        glyph: "D",
        base: "kandelo:shell@abi44",
      },
    });
    validateKandeloDemoConfig(config);
    expect(resolveDemoIdentity(config, "m")).toEqual({
      title: "T",
      summary: "S",
      accent: "#b5301c",
      glyph: "D",
    });
  });

  it("rejects a non-hex accent", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      identity: { title: "T", summary: "S", accent: "red", glyph: "D" },
    }))).toThrow(/profiles\.m\.identity\.accent must be a #rrggbb colour/);
  });

  it("rejects an overlong glyph", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      identity: { title: "T", summary: "S", accent: "#b5301c", glyph: "DOOMY" },
    }))).toThrow(/profiles\.m\.identity\.glyph must be 1 to 4 characters/);
  });

  // Review finding: title and summary were capped while each packages entry
  // was unbounded, so a field the gallery renders as a list could carry
  // arbitrarily long strings.
  it("rejects an overlong package entry", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      identity: {
        title: "T",
        summary: "S",
        accent: "#b5301c",
        glyph: "D",
        packages: ["ok@local", "p".repeat(129)],
      },
    }))).toThrow(
      /profiles\.m\.identity\.packages\[1\] must be at most 128 characters/,
    );
  });

  // Review Focus 4: a machine must not be able to wedge the UI.
  it("rejects display minimums beyond any real viewport", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      display: { minWidth: 99999, minHeight: 100 },
    }))).toThrow(/profiles\.m\.display\.minWidth exceeds the 7680-pixel ceiling/);
  });

  it("accepts sane display minimums", () => {
    expect(() => validateKandeloDemoConfig(withProfile({
      display: { minWidth: 640, minHeight: 480 },
    }))).not.toThrow();
  });

  // Review Focus 2: a dangling default must fail at build time.
  it("rejects a defaultProfile naming a profile that does not exist", () => {
    expect(() => validateKandeloDemoConfig({
      version: 1,
      defaultProfile: "ghost",
      profiles: { m: {} },
    } as unknown as KandeloDemoConfig)).toThrow(
      /defaultProfile "ghost" is not a declared profile/,
    );
  });

  it("resolves a declared defaultProfile", () => {
    const config = {
      version: 1,
      defaultProfile: "m",
      profiles: { m: {} },
    } as unknown as KandeloDemoConfig;
    validateKandeloDemoConfig(config);
    expect(resolveDefaultProfileId(config)).toBe("m");
  });

  it("resolves the sole profile when no default is declared", () => {
    const config = withProfile({});
    validateKandeloDemoConfig(config);
    expect(resolveDefaultProfileId(config)).toBe("m");
  });

  it("resolves null when multiple profiles exist with no declared default", () => {
    const config = {
      version: 1,
      profiles: { a: {}, b: {} },
    } as unknown as KandeloDemoConfig;
    validateKandeloDemoConfig(config);
    expect(resolveDefaultProfileId(config)).toBeNull();
  });
});

describe("resolvers", () => {
  const config = {
    version: 1,
    profiles: {
      bare: {},
      full: { runtime: { memoryGroup: { name: "display", memory: "512M", gpu: true }, features: ["kms"] }, init: { target: "nginx" } },
    },
  } as unknown as KandeloDemoConfig;

  // The schema is profile-only: a machine field is read from the selected
  // profile or from nowhere. There is no top-level copy to fall back to, so
  // one profile's block can never answer for another's.
  it("reads runtime from the selected profile only", () => {
    expect(resolveDemoRuntime(config, "full")).toEqual({
      memoryGroup: { name: "display", memory: "512M", gpu: true },
      features: ["kms"],
      requests: {},
    });
    expect(resolveDemoRuntime(config, "bare")).toEqual({
      features: [],
      requests: {},
    });
  });

  it("returns an empty runtime for an image with no runtime block", () => {
    expect(resolveDemoRuntime(withProfile({}), "m")).toEqual({
      features: [],
      requests: {},
    });
  });

  it("resolves init only where declared", () => {
    expect(resolveDemoInit(config, "full")).toEqual({ target: "nginx" });
    expect(resolveDemoInit(config, "bare")).toBeNull();
  });

  it("resolves null for an unknown profile id", () => {
    expect(resolveDemoInit(config, "nope")).toBeNull();
    expect(resolveDemoDisplay(config, "nope")).toBeNull();
  });
});

describe("profile-only schema", () => {
  // A machine field at the top level used to resolve for every profile.
  // Rejecting it is what keeps one file from having two places to look —
  // and silently ignoring a top-level `init` would boot a different machine
  // than the file describes.
  it.each([
    ["init", { target: "nginx" }],
    ["runtime", { features: ["kms"] }],
    ["identity", { title: "T", summary: "S", accent: "#b5301c", glyph: "D" }],
    ["web", { requiredPorts: [8080] }],
    ["display", { minWidth: 640, minHeight: 480 }],
    ["assets", []],
    ["exchange", { label: "Load WAD" }],
    ["guide", { title: "G" }],
    ["presentation", {
      bootPrimary: "syslog",
      runningPrimary: ["terminal"],
      terminalAccess: "primary",
      internalsAccess: "drawer",
    }],
  ])("rejects a top-level %s block", (key, value) => {
    expect(() => validateKandeloDemoConfig({
      version: 1,
      [key]: value,
      profiles: { m: {} },
    } as unknown as KandeloDemoConfig)).toThrow(
      new RegExp(
        `demo config declares ${key} at the top level; every machine field`
          + " belongs to a profile",
      ),
    );
  });

  it("names every misplaced block at once", () => {
    expect(() => validateKandeloDemoConfig({
      version: 1,
      init: { target: "nginx" },
      web: { requiredPorts: [8080] },
      profiles: { m: {} },
    } as unknown as KandeloDemoConfig)).toThrow(
      /demo config declares init, web at the top level/,
    );
  });

  it("keeps version, defaultProfile, and profiles at the top level", () => {
    expect(() => validateKandeloDemoConfig({
      version: 1,
      defaultProfile: "m",
      profiles: { m: { init: { target: "nginx" } } },
    } as unknown as KandeloDemoConfig)).not.toThrow();
  });
});

describe("tracked demo-config sources", () => {
  it("declares every tracked source", () => {
    expect(TRACKED_DEMO_CONFIG_SOURCES.length).toBe(12);
  });

  it.each(TRACKED_DEMO_CONFIG_SOURCES)("%s parses and validates", (relPath) => {
    const source = readFileSync(join(findRepoRoot(), relPath), "utf8");
    const config = parseKandeloDemoConfig(source);
    expect(config).not.toBeNull();
    expect(() => validateKandeloDemoConfig(config!)).not.toThrow();
  });

  it.each(TRACKED_DEMO_CONFIG_SOURCES)("%s stays under the byte cap", (relPath) => {
    expect(readFileSync(join(findRepoRoot(), relPath)).byteLength)
      .toBeLessThanOrEqual(MAX_KANDELO_DEMO_CONFIG_BYTES);
  });

  /**
   * The shell image's profile overlay is not an image config: it is merged
   * into the base before anything is baked, and the composed result takes
   * `defaultProfile` from the base. An overlay is never independently
   * bootable, so requiring it to name a default would force a value that
   * composition throws away — and the builder now rejects any top-level
   * overlay key other than `version` and `profiles`.
   */
  const COMPOSED_ONLY_SOURCES = new Set<string>([
    "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
  ]);

  it.each(
    TRACKED_DEMO_CONFIG_SOURCES.filter(
      (relPath) => !COMPOSED_ONLY_SOURCES.has(relPath),
    ),
  )("%s declares a resolvable default", (relPath) => {
    const config = parseKandeloDemoConfig(
      readFileSync(join(findRepoRoot(), relPath), "utf8"),
    )!;
    expect(resolveDefaultProfileId(config)).not.toBeNull();
  });

  it.each([...COMPOSED_ONLY_SOURCES])(
    "%s declares only profiles, so composition owns the default",
    (relPath) => {
      const config = parseKandeloDemoConfig(
        readFileSync(join(findRepoRoot(), relPath), "utf8"),
      )!;
      expect(Object.keys(config).sort()).toEqual(["profiles", "version"]);
    },
  );
});


describe("virtual display scale", () => {
  const presentation = { bootPrimary: "syslog", runningPrimary: ["kms"],
    terminalAccess: "drawer", internalsAccess: "drawer" };
  it("preserves a readable bitmap scale in image-owned metadata", () => {
    const config = withProfile({ presentation: { ...presentation, displayScale: 1.5 } });
    validateKandeloDemoConfig(config);
    expect(resolveDemoPresentation(config, "m")?.displayScale).toBe(1.5);
  });
  it.each([0, -1, 0.49, 4.01, Infinity, NaN, "1.5", null])("rejects invalid scale %s", (displayScale) => {
    expect(() => validateKandeloDemoConfig(withProfile({
      presentation: { ...presentation, displayScale },
    }))).toThrow("presentation.displayScale");
  });
});

describe("image-owned exchange hints", () => {
  it("resolves the picker's label and accept filter", () => {
    const config = parseKandeloDemoConfig(JSON.stringify({
      version: 1,
      profiles: { doom: { exchange: { label: "Load WAD", accept: [".WAD"] } } },
    }));
    expect(config).not.toBeNull();
    validateKandeloDemoConfig(config!);
    expect(resolveDemoExchange(config!, "doom")).toEqual({ label: "Load WAD", accept: [".wad"] });
    expect(resolveDemoExchange(config!, "other")).toBeNull();
  });

  it("refuses the retired ingest block rather than ignoring it", () => {
    const config = parseKandeloDemoConfig(JSON.stringify({
      version: 1,
      profiles: {
        selected: {},
        unselected: { ingest: { accept: [".rom"], targetPath: "/game.rom", maxBytes: 1024 } },
      },
    }));
    expect(config).not.toBeNull();
    expect(() => validateKandeloDemoConfig(config!)).toThrow(
      /profiles\.unselected\.ingest is no longer supported: files reach a machine through Kandelo exchange/,
    );
  });

  it("refuses a retired top-level ingest block with the same explanation", () => {
    expect(() => validateKandeloDemoConfig({
      version: 1,
      ingest: { accept: [".wad"], targetPath: "/u.wad", maxBytes: 1 },
      profiles: { m: {} },
    } as unknown as KandeloDemoConfig)).toThrow(
      /^ingest is no longer supported: files reach a machine through Kandelo exchange/,
    );
  });

  it("rejects malformed hints", () => {
    const config = parseKandeloDemoConfig(JSON.stringify({
      version: 1,
      profiles: { x: { exchange: { accept: ["wad"] } } },
    }));
    expect(() => validateKandeloDemoConfig(config!)).toThrow('profiles.x.exchange.accept[0] must be an extension like ".wad"');
  });
});
