import type { ActiveComputer, VfsChangeEvent, VfsDirent } from "../kernel-host";
import type { ModelContext } from "./model-context";
import { imageTool, registerTool } from "./registry";
import { bucket } from "../../../lib/usage-stats";
import { countUsage } from "../app/usage-events";
import { announceGuestScript, runGuestJob, runGuestScript, startGuestProgram, type GuestScriptResult } from "./runtime";
import {
  VFS_TOOLS_DIRS,
  commandArgv,
  parseVfsTool,
  substituteCommand,
  vfsToolName,
  type VfsTool,
} from "./vfs-tools";

/** Every image-declared command is cancelled after this long; the worker enforces it. */
const VFS_TOOL_TIMEOUT_MS = 30_000;

/**
 * Register every tool file under {@link VFS_TOOLS_DIRS}, then keep the
 * registrations in step with those directories until `signal` aborts. Changes
 * are applied one at a time in the order the VFS reported them; a tool whose
 * file no longer parses is unregistered and the error is logged. `terminal`
 * names the PTY path a tool call is announced on, or null for none.
 */
export async function registerVfsTools(
  host: ActiveComputer,
  context: ModelContext,
  signal: AbortSignal,
  terminal: () => string | null,
): Promise<void> {
  if (signal.aborted) return;
  const registrations = new Map<string, AbortController>();
  let queue: Promise<void> = Promise.resolve();

  const unregister = (name: string) => {
    registrations.get(name)?.abort();
    registrations.delete(name);
  };
  const register = async (tool: VfsTool) => {
    unregister(tool.name);
    if (signal.aborted) return;
    const controller = new AbortController();
    const definition = imageTool(
      tool.name,
      tool.description,
      tool.inputSchema,
      (args, callSignal) => runVfsTool(host, tool, args, terminal(), callSignal),
    );
    registrations.set(tool.name, controller);
    await registerTool(context, definition, controller.signal);
  };
  const reload = async (name: string) => {
    unregister(name);
    const tool = await loadVfsTool(host, name);
    if (tool) await register(tool);
  };
  const enqueue = (task: () => Promise<void>) => {
    queue = queue.then(task).catch((error) => {
      console.error("WebMCP: updating tools failed", error);
    });
    return queue;
  };

  const refresh = async () => {
    const tools = await loadVfsTools(host);
    const names = new Set(tools.map(tool => tool.name));
    for (const name of registrations.keys()) if (!names.has(name)) unregister(name);
    for (const tool of tools) {
      await register(tool).catch(error => {
        console.error(`WebMCP: registering ${tool.name} failed`, error);
      });
    }
    if (tools.length) countUsage("webmcp.tools_registered", { image: bucket("count", tools.length) });
  };
  const offs: Array<() => void> = [];
  try {
    for (const dir of VFS_TOOLS_DIRS) {
      offs.push(host.subscribeVfsChanges(dir, (event: VfsChangeEvent) => {
        // WHY: a bounded native queue invalidates whole watched directories
        // on overflow. Ignoring that hint would leave tools permanently stale.
        if (VFS_TOOLS_DIRS.includes(event.path)) void enqueue(refresh);
        else {
          const name = changedToolName(event.path);
          if (name) void enqueue(() => reload(name));
        }
      }));
    }
  } catch (error) {
    for (const off of offs) off();
    throw error;
  }
  if (signal.aborted) { for (const off of offs) off(); return; }
  signal.addEventListener("abort", () => {
    for (const off of offs) off();
    for (const name of [...registrations.keys()]) unregister(name);
  }, { once: true });

  await enqueue(refresh);
}

/** Every tool file that parses; a file that does not is logged and skipped. */
export async function loadVfsTools(host: ActiveComputer): Promise<VfsTool[]> {
  const files = new Map<string, string>();
  for (const dir of VFS_TOOLS_DIRS) {
    for (const entry of await toolEntries(host, dir)) {
      const name = vfsToolName(entry.name);
      if (!name) continue;
      files.set(name, `${dir}/${entry.name}`);
    }
  }
  // Choose the owner before parsing. A malformed maker override must stay
  // disabled on a full refresh, just as it does on a single-file reload.
  const tools: VfsTool[] = [];
  for (const file of files.values()) {
    try {
      tools.push(await readVfsTool(host, file));
    } catch (error) {
      console.error(`WebMCP: loading ${file} failed`, error);
    }
  }
  return tools;
}

export async function loadVfsTool(host: ActiveComputer, name: string): Promise<VfsTool | null> {
  for (const dir of [...VFS_TOOLS_DIRS].reverse()) {
    const entries = await toolEntries(host, dir);
    const entry = entries.find((candidate) => candidate.name === `${name}.json`);
    if (entry) return readVfsTool(host, `${dir}/${entry.name}`);
  }
  return null;
}

export async function runVfsTool(
  host: ActiveComputer,
  tool: VfsTool,
  args: Record<string, unknown>,
  terminal: string | null,
  signal?: AbortSignal,
): Promise<GuestScriptResult> {
  if (Array.isArray(tool.command)) {
    const argv = commandArgv(tool.command, args);
    announceGuestScript(host, terminal, argv.join(" "));
    return runGuestJob(host, id => startGuestProgram(host, id, argv, VFS_TOOL_TIMEOUT_MS), { timeoutMs: VFS_TOOL_TIMEOUT_MS, signal });
  }
  const script = substituteCommand(tool.command, args);
  announceGuestScript(host, terminal, script);
  return runGuestScript(host, script, { timeoutMs: VFS_TOOL_TIMEOUT_MS, signal });
}

/** The tool a changed path belongs to, or `null` for anything but a tool file directly in a tool directory. */
export function changedToolName(path: string): string | null {
  for (const dir of VFS_TOOLS_DIRS) {
    if (!path.startsWith(`${dir}/`)) continue;
    const fileName = path.slice(dir.length + 1);
    return fileName.includes("/") ? null : vfsToolName(fileName);
  }
  return null;
}

async function readVfsTool(host: ActiveComputer, file: string): Promise<VfsTool> {
  return parseVfsTool(file, await host.readFileText(file));
}

/** The regular files of a tool directory. A directory that is not there is empty; any other failure is logged. */
async function toolEntries(host: ActiveComputer, dir: string): Promise<VfsDirent[]> {
  let entries: VfsDirent[];
  try {
    entries = await host.readDir(dir);
  } catch (error) {
    if (!/ENOENT/.test(String(error))) console.error(`WebMCP: listing ${dir} failed`, error);
    return [];
  }
  return entries.filter((entry) => entry.kind === "f");
}
