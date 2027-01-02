// Image-declared dock buttons (`dockActions` in /etc/kandelo/demo.json) for
// the display panes. Each one replaces the computer's foreground program with
// the image's `restart` command; runDemoDockAction owns how. A menu action
// opens a list instead, and the chosen entry's command runs the same way.

import * as React from "react";
import { createPortal } from "react-dom";
import { useDemoDockActions, useActiveComputer, useStatus } from "../kernel-host/react";
import type {
  DemoDockCommandConfig,
  DemoDockMenuActionConfig,
  DemoDockMenuEntryConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";
import {
  dockActionProgramName,
  dockActionProgress,
  followShellOutput,
  runDemoDockAction,
  shellCommandEchoed,
  shellPromptReturned,
  type DockActionPhase,
  type DockActionProgress,
} from "../../../../../web-libs/kandelo-session/src/demo-dock-action";

const PHASE_LABELS: Record<DockActionPhase, string> = {
  stopping: "stopping…",
  starting: "starting…",
  done: "starting…",
};

/** Keep only the tail: progress lives at the end of the output. */
const OUTPUT_TAIL_CHARS = 8192;

interface Following {
  label: string;
  progress: DockActionProgress;
}

/**
 * The buttons for the dock and the toasts for the stage. `controls` is null
 * when the computer is not running or its image declares no actions.
 *
 * `frameCount` is the display's presented-frame counter. With one, the
 * command's output is followed until the display is presenting again. An
 * ownerless KMS display returns to the terminal, where that output is visible;
 * the stage's toasts are only visible when the stage is selected. Without one
 * (null) there is no signal for "running again", so no progress is shown.
 * `readFrameCount` samples the live counter at restart: rendered UI state
 * can lag behind presentations made while the old process was stopping.
 */
export function useDockActions(
  testIdPrefix: "kms" | "fb",
  frameCount: number | null = null,
  stop?: () => Promise<void>,
  readFrameCount?: () => number,
  terminalPath?: string,
): {
  controls: React.ReactNode;
  toasts: React.ReactNode;
} {
  const host = useActiveComputer();
  const status = useStatus();
  const actions = useDemoDockActions();
  const [running, setRunning] = React.useState<{ id: string; phase: DockActionPhase } | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [following, setFollowing] = React.useState<Following | null>(null);
  const frameCountRef = React.useRef(frameCount);
  frameCountRef.current = frameCount;
  const baselineRef = React.useRef<number | null>(null);
  const stopFollowingRef = React.useRef<(() => void) | null>(null);
  const followingGenerationRef = React.useRef(0);

  const stopFollowing = React.useCallback(() => {
    followingGenerationRef.current++;
    stopFollowingRef.current?.();
    stopFollowingRef.current = null;
    baselineRef.current = null;
    setFollowing(null);
  }, []);
  React.useEffect(() => stopFollowing, [stopFollowing]);
  React.useEffect(() => {
    if (status !== "running") stopFollowing();
  }, [status, stopFollowing]);

  // A new presentation is sufficient: static menus may draw once and
  // then wait for input, so requiring animation leaves them "starting".
  React.useEffect(() => {
    const baseline = baselineRef.current;
    if (baseline === null || frameCount === null) return;
    if (frameCount > baseline) stopFollowing();
  }, [frameCount, stopFollowing]);

  // `buttonId` is the dock button that shows the phase: the action's own,
  // or the menu's when the command is one of its entries.
  const run = React.useCallback(async (action: DemoDockCommandConfig, buttonId: string) => {
    if (running !== null) return;
    stopFollowing();
    const generation = followingGenerationRef.current;
    // A queued restart belongs to the computer it was asked of: not to one
    // that stopped, nor to one booted in its place. Watch the host itself,
    // since this pane may unmount before the command is written.
    let computerLeftRunning = host.getStatus() !== "running";
    const unsubscribeStatus = host.subscribeStatus((value) => {
      if (value !== "running") computerLeftRunning = true;
    });
    setError(null);
    setRunning({ id: buttonId, phase: "stopping" });
    const programName = dockActionProgramName(action.restart);
    let output = "";
    let commandStarted = false;
    try {
      await runDemoDockAction(host, action, {
        // The pane names the display: a KMS program runs grouped.
        display: testIdPrefix === "kms" ? "kms" : "framebuffer",
        stop,
        terminalPath,
        onPhase: async (phase) => {
          // Dispatch may still be waiting on the old prompt during teardown.
          if (computerLeftRunning) throw new Error("Dock action cancelled");
          // The pane can unmount mid-action. On /dev/fb0 it does exactly
          // that when this action ends the display's owner, so unmounting
          // ends progress following, not the restart the user asked for.
          if (followingGenerationRef.current !== generation) return;
          setRunning({ id: buttonId, phase });
          if (phase !== "starting" || frameCountRef.current === null) return;
          // Follow this command until its display starts presenting.
          baselineRef.current = readFrameCount?.() ?? frameCountRef.current;
          setFollowing({ label: action.label, progress: { status: null, percent: null } });
          const unsubscribe = await followShellOutput(host, (text) => {
            // A queued notification must not revive completed progress.
            if (followingGenerationRef.current !== generation) return;
            output = (output + text).slice(-OUTPUT_TAIL_CHARS);
            const progress = dockActionProgress(output, programName);
            // The prompt from the stopped foreground process can still reach
            // this subscriber before the shell echoes the replacement.
            commandStarted ||= shellCommandEchoed(output, action.restart) || progress.status !== null;
            if (commandStarted && shellPromptReturned(output)) {
              // It exited instead of taking over the display: its last word
              // is the explanation.
              stopFollowing();
              setError(`${action.label}: ${progress.status ?? "the command exited"}`);
              return;
            }
            // Every chunk of terminal output arrives here; most leave the
            // progress as it was. Keeping the same state then skips a
            // render. (The progress shows only in this pane's toast; the
            // dock controls depend on `busy`, not on it.)
            setFollowing((previous) => previous !== null && previous.label === action.label
              && previous.progress.status === progress.status && previous.progress.percent === progress.percent
              ? previous : { label: action.label, progress });
          }, terminalPath);
          // Following can end while attachPty is still in flight (a frame
          // arrived, or the pane unmounted); the command is still written.
          if (followingGenerationRef.current !== generation) {
            unsubscribe();
            return;
          }
          stopFollowingRef.current = unsubscribe;
        },
      });
    } catch (err) {
      if (followingGenerationRef.current !== generation) return;
      stopFollowing();
      setError(`${action.label}: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      unsubscribeStatus();
      setRunning(null);
    }
  }, [host, running, stopFollowing, stop, readFrameCount, terminalPath]);

  // The controls show only whether the dock is busy, never the progress.
  // They are handed to the parent through an effect (the display pane's
  // onDockControlsChange), so a memo keyed on the progress built new
  // elements for every progress change and the effect set the parent's
  // state each time: under a stream of output (a restart, ScummVM's
  // download percentages) React's development-mode counter of nested
  // passive-effect updates reported "Maximum update depth exceeded"
  // (Tasks 6b-8 review M3). Keyed on `busy`, progress never reaches it.
  const busy = running !== null || following !== null;
  const controls = React.useMemo(() => {
    if (status !== "running" || actions.length === 0) return null;
    return actions.map((action) => {
      const label = running?.id === action.id ? PHASE_LABELS[running.phase] : action.label;
      if ("menu" in action) {
        return (
          <DockMenu
            key={action.id}
            action={action}
            label={label}
            testIdPrefix={testIdPrefix}
            disabled={busy}
            onPick={(entry) => void run(entry, action.id)}
          />
        );
      }
      return (
        <button
          key={action.id}
          type="button"
          className="kdemo-surface-action"
          data-testid={`${testIdPrefix}-dock-action-${action.id}`}
          title={action.description}
          disabled={busy}
          onClick={() => void run(action, action.id)}
        >
          {label}
        </button>
      );
    });
  }, [actions, busy, run, running, status, testIdPrefix]);

  const toasts = (
    <>
      {following && (
        <div
          className="kdemo-toast kdemo-progress"
          data-testid={`${testIdPrefix}-dock-action-progress`}
          role="status"
          aria-live="polite"
        >
          <span className="kdemo-progress-text">
            <span className="kdemo-progress-label">{following.label}</span>
            <span data-testid={`${testIdPrefix}-dock-action-status`}>
              {following.progress.status ?? "starting…"}
              {following.progress.percent !== null && ` ${Math.floor(following.progress.percent)}%`}
            </span>
          </span>
          {following.progress.percent !== null && (
            <progress
              className="kdemo-progress-bar"
              max={100}
              value={following.progress.percent}
            />
          )}
        </div>
      )}
      {error && running === null && !following && (
        <div
          className="kdemo-toast"
          data-error="true"
          data-testid={`${testIdPrefix}-dock-action-error`}
          role="alert"
        >
          {error}
          <button
            type="button"
            className="kdemo-toast-dismiss"
            onClick={() => setError(null)}
            aria-label="Dismiss error"
          >
            ×
          </button>
        </div>
      )}
    </>
  );

  return { controls, toasts };
}

/**
 * A dock button that opens its action's entries above the dock. Entries an
 * image declares `unavailable` stay listed, disabled, with the reason: the
 * gap is part of what the computer can and cannot do.
 *
 * The list renders into document.body, fixed above the button: the dock's
 * control row clips what overflows it, and the stage above the dock (whose
 * canvas takes the pointer) would cover a list positioned inside the dock.
 */
function DockMenu({
  action,
  label,
  testIdPrefix,
  disabled,
  onPick,
}: {
  action: DemoDockMenuActionConfig;
  label: string;
  testIdPrefix: string;
  disabled: boolean;
  onPick: (entry: DemoDockCommandConfig) => void;
}): React.ReactElement {
  const [anchor, setAnchor] = React.useState<{ right: number; bottom: number } | null>(null);
  const open = anchor !== null;
  const buttonRef = React.useRef<HTMLButtonElement>(null);
  const listRef = React.useRef<HTMLDivElement>(null);
  const setOpen = React.useCallback((next: boolean) => {
    const rect = buttonRef.current?.getBoundingClientRect();
    setAnchor(next && rect
      ? { right: window.innerWidth - rect.right, bottom: window.innerHeight - rect.top + 6 }
      : null);
  }, []);
  React.useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!buttonRef.current?.contains(target) && !listRef.current?.contains(target)) {
        setOpen(false);
      }
    };
    // The list is placed for the button's position when it opened.
    const onResize = () => setOpen(false);
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onResize);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
    };
  }, [open, setOpen]);
  React.useEffect(() => {
    if (disabled) setOpen(false);
  }, [disabled, setOpen]);

  const pick = (entry: DemoDockMenuEntryConfig) => {
    if (!("restart" in entry)) return;
    setOpen(false);
    onPick({ id: entry.id, label: entry.label, restart: entry.restart });
  };

  return (
    <span className="kdemo-dock-menu">
      <button
        ref={buttonRef}
        type="button"
        className="kdemo-surface-action"
        data-testid={`${testIdPrefix}-dock-action-${action.id}`}
        title={action.description}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen(!open)}
      >
        {label} ▾
      </button>
      {anchor !== null && createPortal(
        <div
          ref={listRef}
          className="kdemo-dock-menu-list"
          style={{ right: anchor.right, bottom: anchor.bottom }}
          role="menu"
          aria-label={action.label}
          data-testid={`${testIdPrefix}-dock-menu-${action.id}`}
        >
          {action.menu.map((entry, index) => {
            const group = entry.group !== undefined
              && entry.group !== action.menu[index - 1]?.group
              ? entry.group
              : null;
            const unavailable = "unavailable" in entry ? entry.unavailable : null;
            return (
              <React.Fragment key={entry.id}>
                {group !== null && <div className="kdemo-dock-menu-group">{group}</div>}
                <button
                  type="button"
                  role="menuitem"
                  className="kdemo-dock-menu-item"
                  data-testid={`${testIdPrefix}-dock-menu-entry-${entry.id}`}
                  disabled={unavailable !== null}
                  title={unavailable ?? undefined}
                  onClick={() => pick(entry)}
                >
                  <span className="kdemo-dock-menu-label">{entry.label}</span>
                  <span className="kdemo-dock-menu-detail">
                    {unavailable !== null ? "unavailable" : entry.detail}
                  </span>
                  {unavailable !== null && (
                    <span className="kdemo-dock-menu-reason">{unavailable}</span>
                  )}
                </button>
              </React.Fragment>
            );
          })}
        </div>,
        document.body,
      )}
    </span>
  );
}
