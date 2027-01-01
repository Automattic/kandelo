/**
 * PtyTerminal — connects xterm.js to a BrowserComputer PTY.
 *
 * Provides a real terminal experience: ANSI escape rendering, cursor,
 * scrollback, line editing via kernel line discipline, and proper
 * isatty()/termios for programs.
 */
import { Terminal, type ITerminalOptions } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import type { BrowserComputer } from "@host/owner/browser/computer";
import type { TerminalLinkContext } from "../../../web-libs/kandelo-session/src/terminal-links";
import { registerTerminalLinks } from "./terminal-links";
import { loadTerminalBaseFont, TerminalFontWriter } from "./terminal-fonts";

const encoder = new TextEncoder();

export interface PtyTerminalOptions extends ITerminalOptions {
  /** Whether to auto-fit the terminal to its container on resize (default: true) */
  autoFit?: boolean;
  /**
   * Supplies the terminal link policy's view of the world, re-read on every
   * hover. Defaults to "this page, no computer web bridge": same-origin URLs
   * open with a referrer, everything else opens without one, and loopback URLs
   * the computer prints stay unlinked because nothing forwards its ports.
   */
  linkContext?: () => TerminalLinkContext;
}

export class PtyTerminal {
  readonly terminal: Terminal;
  private fitAddon: FitAddon;
  private pid = -1;
  private readonly ready: Promise<void>;
  private output?: TerminalFontWriter;
  private disposed = false;
  private kernel: BrowserComputer;
  private disposables: Array<{ dispose(): void }> = [];
  private resizeObserver: ResizeObserver | null = null;
  private linksDisposable: { dispose(): void } | null = null;

  constructor(container: HTMLElement, kernel: BrowserComputer, options?: PtyTerminalOptions) {
    this.kernel = kernel;

    const { autoFit, linkContext, ...termOptions } = options ?? {};

    this.terminal = new Terminal({
      cursorBlink: true,
      fontSize: 14,
      fontFamily: "'SF Mono', 'Fira Code', 'Cascadia Code', monospace",
      theme: {
        background: "#1e1e1e",
        foreground: "#d4d4d4",
        cursor: "#d4d4d4",
      },
      ...termOptions,
    });

    this.fitAddon = new FitAddon();
    this.terminal.loadAddon(this.fitAddon);
    const open = () => {
      if (this.disposed) return;
      this.terminal.open(container);
      this.fitAddon.fit();
      this.linksDisposable = registerTerminalLinks(
        this.terminal,
        linkContext ?? (() => ({ pageUrl: window.location.href, computer: null })),
      );
      if (autoFit !== false) {
        this.resizeObserver = new ResizeObserver(() => this.fit());
        this.resizeObserver.observe(container);
      }
    };
    if (termOptions.fontFamily) {
      open();
      this.ready = Promise.resolve();
    } else {
      this.ready = loadTerminalBaseFont(container.ownerDocument).then(family => {
        if (this.disposed) return;
        this.terminal.options.fontFamily = family;
        this.output = new TerminalFontWriter(this.terminal, container.ownerDocument);
        open();
      });
    }
  }

  /**
   * Run a program on this terminal: a file of the computer, or its bytes.
   * Resolves with its exit status.
   */
  async spawn(
    program: string | ArrayBuffer,
    argv: string[],
    options?: { env?: string[]; cwd?: string; uid?: number; gid?: number },
  ): Promise<number> {
    await this.waitUntilOpen();
    // The program finds the terminal's size at once. Some look only then, and a
    // later change could interrupt what they draw first.
    const { pid, exit } = await this.kernel.spawn(program, argv, {
      ...options,
      pty: true,
      ptyCols: this.terminal.cols,
      ptyRows: this.terminal.rows,
    });
    this.pid = pid;
    this.kernel.onPtyOutput(pid, this.onPtyOutput);
    this.disposables.push(
      this.terminal.onData((data: string) => {
        if (this.pid >= 0) this.kernel.ptyWrite(this.pid, encoder.encode(data));
      }),
      this.terminal.onResize(({ cols, rows }) => {
        if (this.pid >= 0) this.kernel.ptyResize(this.pid, rows, cols);
      }),
    );
    return exit;
  }

  private readonly onPtyOutput = (data: Uint8Array): void => {
    if (!this.disposed) (this.output ?? this.terminal).write(data);
  };

  private async waitUntilOpen(): Promise<void> {
    await this.ready;
    if (this.disposed) throw new Error("Terminal is disposed");
  }

  /** Write data to the PTY (for injecting input programmatically). */
  write(data: string | Uint8Array): void {
    if (this.pid < 0) return;
    const bytes = typeof data === "string" ? encoder.encode(data) : data;
    this.kernel.ptyWrite(this.pid, bytes);
  }

  /** Fit the terminal to its container and update PTY winsize. */
  fit(): void {
    this.fitAddon.fit();
    if (this.pid >= 0) {
      this.kernel.ptyResize(this.pid, this.terminal.rows, this.terminal.cols);
    }
  }

  /** Dispose the terminal and all event listeners. */
  dispose(): void {
    this.disposed = true;
    this.output?.dispose();
    this.pid = -1;
    for (const d of this.disposables) {
      d.dispose();
    }
    this.disposables = [];
    if (this.resizeObserver) {
      this.resizeObserver.disconnect();
      this.resizeObserver = null;
    }
    if (this.linksDisposable) {
      this.linksDisposable.dispose();
      this.linksDisposable = null;
    }
    this.terminal.dispose();
  }
}
