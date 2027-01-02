// Shell pane — xterm.js attached to a PtyHandle from host.attachPty().
//
// Falls back to a placeholder banner before the PTY is ready (and while
// status === 'idle' / 'booting'). Resizes the PTY when xterm fits its
// container. Disposes the terminal on unmount.

import * as React from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";

import { useComputerProgress, useActiveComputer, useProgramsOfOtherVersion, useStatus } from "../kernel-host/react";
import type { PtyHandle } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import type { TerminalLinkContext } from "../../../../../web-libs/kandelo-session/src/terminal-links";
import { registerTerminalLinks } from "../../../lib/terminal-links";
import { loadTerminalBaseFont, TerminalFontWriter } from "../../../lib/terminal-fonts";
import { requestTerminalAutoFocus } from "./terminal-focus";
import { useExchangeDrop } from "../app/exchange-drop";
import { ExchangeDropOverlay } from "../app/ExchangeToasts";
import { parseWebPreviewAddress, PREVIEW_OSC, PREVIEW_OSC_PREFIX } from "../../../../../web-libs/kandelo-session/src/web-preview-address";

export interface ShellProps {
  onPreviewError?: (message: string) => void;
  dragProps?: import("./PaneHead").PaneHeadDragProps;
  onCollapse?: () => void;
  onMaximize?: () => void;
  isMax?: boolean;
  autoFocus?: boolean;
  visible?: boolean;
  terminals?: ShellTerminal[];
  activeTerminalId?: string;
  onActiveTerminalId?: (id: string) => void;
  onAddTerminal?: () => void;
}

export interface ShellTerminal {
  id: string;
  label: string;
  path: string;
}

export function createShellTerminal(index: number): ShellTerminal {
  return {
    id: `tty-${index}`,
    label: `TTY${index}`,
    path: `/dev/pts/${index - 1}`,
  };
}

export const Shell: React.FC<ShellProps> = ({
  onPreviewError,
  autoFocus = false,
  visible = true,
  terminals: controlledTerminals,
  activeTerminalId: controlledActiveTerminalId,
  onActiveTerminalId,
}) => {
  const [localTerminals] = React.useState<ShellTerminal[]>(() => [createShellTerminal(1)]);
  const [localActiveTerminalId, setLocalActiveTerminalId] = React.useState("tty-1");
  const [visitedTerminalIds, setVisitedTerminalIds] = React.useState<Set<string>>(() => new Set());

  const terminals = controlledTerminals ?? localTerminals;
  const activeTerminalId = controlledActiveTerminalId ?? localActiveTerminalId;
  const activeTerminal = terminals.find((terminal) => terminal.id === activeTerminalId) ?? terminals[0];
  const focusTerminalRef = React.useRef<(() => void) | null>(null);
  const setFocusTerminal = React.useCallback((focusTerminal: (() => void) | null) => {
    focusTerminalRef.current = focusTerminal;
  }, []);

  const setActiveTerminal = React.useCallback((id: string) => {
    if (onActiveTerminalId) onActiveTerminalId(id);
    else setLocalActiveTerminalId(id);
  }, [onActiveTerminalId]);

  React.useEffect(() => {
    if (!activeTerminal && terminals[0]) setActiveTerminal(terminals[0].id);
  }, [activeTerminal, setActiveTerminal, terminals]);

  React.useEffect(() => {
    setVisitedTerminalIds((previous) => {
      const next = new Set(terminals.filter((item) =>
        item.id === activeTerminal?.id || previous.has(item.id),
      ).map((item) => item.id));
      if (next.size === previous.size && [...next].every((id) => previous.has(id))) return previous;
      return next;
    });
  }, [activeTerminal?.id, terminals]);

  const exchangeDrop = useExchangeDrop(useStatus() === "running");

  return (
    <div
      className="kshell-surface"
      data-drag-active={exchangeDrop.dragActive ? "true" : "false"}
      onPointerDown={() => {
        focusTerminalRef.current?.();
      }}
      {...exchangeDrop.handlers}
    >
      <ExchangeDropOverlay active={exchangeDrop.dragActive} refused={exchangeDrop.refused} testId="shell-exchange-dropzone" />
      {terminals.filter((item) => item.id === activeTerminal?.id || visitedTerminalIds.has(item.id)).map((item) => (
        <ShellTerminalHost
          key={item.id}
          terminal={item}
          active={visible && item.id === activeTerminal?.id}
          autoFocus={autoFocus}
          onFocusTerminalChange={setFocusTerminal}
          onPreviewError={onPreviewError}
        />
      ))}
    </div>
  );
};

const ShellTerminalHost: React.FC<{
  onPreviewError?: (message: string) => void;
  terminal: ShellTerminal;
  active: boolean;
  autoFocus: boolean;
  onFocusTerminalChange: (focusTerminal: (() => void) | null) => void;
}> = ({ terminal, active, autoFocus, onFocusTerminalChange, onPreviewError }) => {
  const host = useActiveComputer();
  const status = useStatus();
  const programsOfOtherVersion = useProgramsOfOtherVersion();
  const containerRef = React.useRef<HTMLDivElement>(null);
  const terminalRef = React.useRef<Terminal | null>(null);
  const ptyRef = React.useRef<PtyHandle | null>(null);
  const fitTerminalRef = React.useRef<(() => void) | null>(null);
  const viewRef = React.useRef({ active, autoFocus });
  viewRef.current = { active, autoFocus };
  const [fontFamily, setFontFamily] = React.useState<string | null>(null);
  const [attached, setAttached] = React.useState(false);
  const [attachError, setAttachError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!active) return;
    onFocusTerminalChange(() => {
      terminalRef.current?.focus();
    });
    return () => onFocusTerminalChange(null);
  }, [active, onFocusTerminalChange]);

  React.useEffect(() => {
    if (status !== "running" || fontFamily !== null) return;
    let active = true;
    void loadTerminalBaseFont(document).then(family => {
      if (active) setFontFamily(family);
    });
    return () => { active = false; };
  }, [status, fontFamily]);

  React.useEffect(() => {
    // Don't open the PTY until the kernel is running. The chassis-driven
    // status comes from useStatus after the live boot path finishes.
    if (status !== "running") return;
    if (!containerRef.current || fontFamily === null) return;

    // React StrictMode mounts this effect twice. Clear renderer nodes that
    // xterm leaves behind without removing the host-owned logical PTY.
    containerRef.current.replaceChildren();

    const term = new Terminal({
      cursorBlink: true,
      fontSize: 13,
      fontFamily,
      theme: readShellTheme(containerRef.current),
      allowProposedApi: true,
    });
    terminalRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    const output = new TerminalFontWriter(term, containerRef.current.ownerDocument);
    term.open(containerRef.current);
    const applyTheme = () => {
      term.options.theme = readShellTheme(containerRef.current);
    };
    applyTheme();
    const themeObserver = new MutationObserver(applyTheme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-k-theme", "data-k-mode", "style"],
    });
    const links = registerTerminalLinks(term, (): TerminalLinkContext => {
      // Pull the preview on demand rather than subscribing. This callback only
      // runs while resolving a hovered link, and `setWebPreviewPendingRequests`
      // fires on every HTTP request through the bridge — subscribing here would
      // re-render the live terminal host on each one.
      const preview = host.getWebPreview();
      // Loopback URLs the computer prints are reachable from the page only
      // through a running HTTP bridge, and only on the one port it forwards.
      const computer = preview && preview.status === "running" && typeof preview.port === "number"
        ? { url: preview.url, port: preview.port }
        : null;
      return { pageUrl: window.location.href, computer };
    });
    let replayingHistory = true;
    const previewFailure = (error: unknown) => {
      if (disposed) return;
      const message = `Preview failed: ${error instanceof Error ? error.message : String(error)}`;
      output.write(`\r\n${message}\r\n`);
      onPreviewError?.(message);
    };
    const previewRequests = term.parser.registerOscHandler(PREVIEW_OSC, data => {
      if (!data.startsWith(PREVIEW_OSC_PREFIX)) return false;
      if (replayingHistory) return true;
      try {
        const target = parseWebPreviewAddress(data.slice(PREVIEW_OSC_PREFIX.length));
        if (!host.openWebPreview) throw new Error("This computer cannot open a web preview");
        void host.openWebPreview(target).catch(previewFailure);
      } catch (error) { previewFailure(error); }
      return true;
    });
    let unsubData = () => {};
    let disposed = false;
    // Fitting depends on the flex layout, dock space and character metrics.
    // Observe visible layout before fitting, then resettle after fonts load
    // so a shell started with xterm's initial dimensions receives its size.
    const fitNow = () => {
      if (disposed || !viewRef.current.active || !containerRef.current) return;
      if (containerRef.current.clientWidth === 0 || containerRef.current.clientHeight === 0) return;
      try {
        fit.fit();
      } catch {
        /* xterm can throw if measured before layout; a later pass retries */
      }
    };
    let intersects = false;
    let fitFrame = 0;
    const safeFit = () => {
      if (disposed || !viewRef.current.active || !intersects || fitFrame) return;
      fitFrame = window.requestAnimationFrame(() => {
        fitFrame = 0;
        fitNow();
      });
    };
    // Why: xterm suspends its renderer while hidden. Fitting before its
    // visibility callback resumes rendering can size the scroll range from
    // the old row count and strand new output below the visible terminal.
    // Fit on the frame after visibility is observed, preserving scrollback.
    const fitVisibility = new IntersectionObserver((entries) => {
      const entry = entries.at(-1);
      if (!entry) return;
      intersects = entry.isIntersecting;
      safeFit();
    });
    fitVisibility.observe(term.element!);

    fitTerminalRef.current = safeFit;
    safeFit();
    const focusTerminal = () => {
      if (disposed || !viewRef.current.active) return;
      term.focus();
      window.requestAnimationFrame(() => {
        if (!disposed && viewRef.current.active) term.focus();
      });
    };
    const onDocumentPointerDown = (event: PointerEvent) => {
      if (!viewRef.current.active) return;
      const surface = containerRef.current?.closest(".kshell-surface");
      if (!(surface instanceof HTMLElement)) return;
      if (shouldIgnoreTerminalFocusTarget(event.target)) return;

      const rect = surface.getBoundingClientRect();
      if (
        event.clientX < rect.left ||
        event.clientX > rect.right ||
        event.clientY < rect.top ||
        event.clientY > rect.bottom
      ) {
        return;
      }
      focusTerminal();
    };
    const focusTerm = () => {
      const container = containerRef.current;
      if (!container) return;
      requestTerminalAutoFocus({
        autoFocus: viewRef.current.autoFocus && viewRef.current.active,
        container,
        focusTerminal: () => term.focus(),
        isDisposed: () => disposed || !viewRef.current.active,
      });
    };
    // The terminal takes the keyboard before its shell is attached. What is
    // typed until then waits for the shell, as a terminal's own input does.
    const typedAhead: string[] = [];
    let send = (data: string): void => { typedAhead.push(data); };
    const onInput = term.onData((data) => send(data));
    focusTerm();
    document.addEventListener("pointerdown", onDocumentPointerDown, true);

    void (async () => {
      try {
        const pty = await host.attachPty(terminal.path, {
          cols: term.cols,
          rows: term.rows,
        });
        if (disposed) {
          pty.close();
          return;
        }
        ptyRef.current = pty;
        unsubData = pty.onData((bytes) => output.write(bytes));
        output.write("", () => { replayingHistory = false; });
        send = (data) => pty.write(data);
        typedAhead.splice(0).forEach(send);
        const onResize = term.onResize(({ cols, rows }) => {
          if (viewRef.current.active) pty.resize(cols, rows);
        });
        const ro = new ResizeObserver(() => {
          safeFit();
        });
        ro.observe(containerRef.current!);
        setAttached(true);
        focusTerm();

        // The shell was spawned with the first (possibly premature) fit. Re-fit
        // once the browser has laid out and painted this subtree (two frames)
        // and once web fonts have settled, then push the result to the PTY.
        // term.onResize only fires when the dimensions actually change, so an
        // explicit resize is needed for the case where the corrected fit equals
        // the size the shell was spawned with yet the kernel winsize is stale.
        // Without this the terminal only becomes correct after a manual window
        // resize (the sole event that re-fits).
        let rafId = 0;
        const resettle = () => {
          safeFit();
          if (!disposed && viewRef.current.active) pty.resize(term.cols, term.rows);
        };
        rafId = window.requestAnimationFrame(() => {
          rafId = window.requestAnimationFrame(resettle);
        });
        void document.fonts?.ready?.then(() => {
          if (!disposed) resettle();
        });

        // store extra disposers via the unsubData closure
        const origUnsubData = unsubData;
        unsubData = () => {
          origUnsubData();
          onInput.dispose();
          onResize.dispose();
          ro.disconnect();
          if (rafId) window.cancelAnimationFrame(rafId);
        };
      } catch (err) {
        setAttachError(err instanceof Error ? err.message : String(err));
      }
    })();

    return () => {
      disposed = true;
      try { unsubData(); } catch { /* noop */ }
      if (ptyRef.current) {
        try { ptyRef.current.close(); } catch { /* noop */ }
        ptyRef.current = null;
      }
      document.removeEventListener("pointerdown", onDocumentPointerDown, true);
      themeObserver.disconnect();
      fitVisibility.disconnect();
      if (fitFrame) window.cancelAnimationFrame(fitFrame);
      links.dispose();
      previewRequests.dispose();
      output.dispose();
      term.dispose();
      terminalRef.current = null;
      fitTerminalRef.current = null;
      setAttached(false);
    };
  }, [host, status, terminal.path, fontFamily, onPreviewError]);

  React.useEffect(() => {
    if (!active) return;
    // A terminal keeps parsing output while hidden. On reveal, fit to the
    // current container and repaint its retained screen, including alternate
    // screen and parser state that cannot be recovered from a byte-history tail.
    const frame = requestAnimationFrame(() => {
      fitTerminalRef.current?.();
      const term = terminalRef.current;
      const container = containerRef.current;
      if (!term || !container) return;
      term.refresh(0, term.rows - 1);
      requestTerminalAutoFocus({ autoFocus, container,
        focusTerminal: () => term.focus(),
        isDisposed: () => terminalRef.current !== term || !viewRef.current.active });
    });
    return () => cancelAnimationFrame(frame);
  }, [active, autoFocus, status, fontFamily]);

  return (
    <div className="kshell-terminal-slot" hidden={!active} aria-hidden={!active}>
      {status === "running" ? (
        <div className="kshell-host" ref={containerRef} />
      ) : (
        <PreBoot status={status} />
      )}
      {attachError && !programsOfOtherVersion && (
        <div style={{ color: "var(--k-err-ink)", padding: "8px 12px", fontFamily: "var(--k-font-mono)", fontSize: 11 }}>
          attachPty failed: {attachError}
        </div>
      )}
      {/* attached is used purely to keep the effect's value in sync with
          React's reconciler; intentionally not rendered. */}
      <span style={{ display: "none" }}>{attached ? "attached" : "idle"}</span>
    </div>
  );
};

const PreBoot: React.FC<{ status: string }> = ({ status }) => {
  const progress = useComputerProgress();
  // Name the image actually being loaded. Before the load starts there is
  // nothing truthful to show, so say so rather than printing a stand-in.
  const image = progress?.label ?? "(not loaded yet)";

  return (
    <div className="kshell-placeholder">
      <pre style={{
        margin: "0 0 10px",
        color: "var(--k-accent-ink)",
        fontFamily: "inherit",
        fontSize: 11,
        lineHeight: 1.1,
      }}>
{`      (        Kandelo Linux 6.8.0
       )       Starting a Kandelo computer.
      (
 ___|||___     status: ${status}
|  | | |  |    image: ${image}
|__|_|_|__|    Waiting for the kernel to reach 'running'.`}
      </pre>
      <span className="kshell-dim">maker@kandelo</span>
      <span className="kshell-dim">:~$ </span>
      <span className="kshell-cursor" />
    </div>
  );
};

function readShellTheme(element: HTMLElement | null) {
  const styles = getComputedStyle(element ?? document.documentElement);
  const background = cssToken(styles, "--k-shell-bg", "#1e2327");
  return {
    background,
    foreground: cssToken(styles, "--k-shell-text", "#e5e6e6"),
    cursor: cssToken(styles, "--k-shell-prompt", "#fcd34d"),
    cursorAccent: background,
    selectionBackground: cssToken(styles, "--k-shell-selection", "rgba(56, 88, 233, 0.32)"),
    black: cssToken(styles, "--k-shell-ansi-black", "#1e2327"),
    red: cssToken(styles, "--k-shell-ansi-red", "#fa383e"),
    green: cssToken(styles, "--k-shell-ansi-green", "#00a400"),
    yellow: cssToken(styles, "--k-shell-ansi-yellow", "#ffba00"),
    blue: cssToken(styles, "--k-shell-ansi-blue", "#3858e9"),
    magenta: cssToken(styles, "--k-shell-ansi-magenta", "#a855f7"),
    cyan: cssToken(styles, "--k-shell-ansi-cyan", "#0891b2"),
    white: cssToken(styles, "--k-shell-ansi-white", "#e5e6e6"),
    brightBlack: cssToken(styles, "--k-shell-ansi-bright-black", "#9ca3af"),
    brightRed: cssToken(styles, "--k-shell-ansi-bright-red", "#ff8a8f"),
    brightGreen: cssToken(styles, "--k-shell-ansi-bright-green", "#7ee787"),
    brightYellow: cssToken(styles, "--k-shell-ansi-bright-yellow", "#fcd34d"),
    brightBlue: cssToken(styles, "--k-shell-ansi-bright-blue", "#93a4ff"),
    brightMagenta: cssToken(styles, "--k-shell-ansi-bright-magenta", "#d8b4fe"),
    brightCyan: cssToken(styles, "--k-shell-ansi-bright-cyan", "#67e8f9"),
    brightWhite: cssToken(styles, "--k-shell-ansi-bright-white", "#ffffff"),
  };
}

function cssToken(styles: CSSStyleDeclaration, name: string, fallback: string): string {
  return styles.getPropertyValue(name).trim() || fallback;
}

function shouldIgnoreTerminalFocusTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return target.closest([
    ".kdock-shell",
    ".kdock-popover",
    ".kdock-pane",
    ".kdock-pane-dismiss-layer",
    ".kdock-popover-dismiss-layer",
    ".kshare-backdrop",
    ".kdownload-toasts",
    "dialog",
    "[role='dialog']",
    "[popover]",
    "a",
    "button",
    "input",
    "select",
    "textarea",
    "[role='button']",
    "[role='tab']",
  ].join(",")) !== null;
}
