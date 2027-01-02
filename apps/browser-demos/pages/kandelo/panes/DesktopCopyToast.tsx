// A copy that was made in the desktop with no copy key of the person, as from a
// menu. Browsers let a page write the clipboard only within a gesture on the
// page, so the pane offers a button, whose click is that gesture. The text
// itself stays in the computer until then.
import * as React from "react";
import { DESKTOP_COPY_OFFER_MS, type ClipboardState } from "../../../../../web-libs/kandelo-session/src/clipboard-paste";

export function DesktopCopyToast({ state, pointerLocked, copy }: {
  state: ClipboardState;
  /** The desktop holds the pointer, as it does after a click in it, so the
   * person has to free it before they can click here. */
  pointerLocked: boolean;
  /** Puts the desktop's text on the person's clipboard. */
  copy: () => Promise<unknown>;
}): React.ReactElement | null {
  /** The copy that the person took or sent away, or whose time is over. */
  const [done, setDone] = React.useState<number | null>(null);
  const [failed, setFailed] = React.useState(false);
  const number = state.copy;
  React.useEffect(() => {
    if (number === null) return;
    setFailed(false);
    // The time starts again when the pointer is free.
    const timer = setTimeout(() => setDone(number), DESKTOP_COPY_OFFER_MS);
    return () => clearTimeout(timer);
  }, [number, pointerLocked]);
  if (failed) {
    return (
      <div className="kdemo-toast" data-error="true" data-testid="kms-desktop-copy-error" role="alert">
        Your browser did not take the text. Copy it again in the desktop.
        <button type="button" className="kdemo-toast-dismiss" aria-label="Dismiss error"
          onClick={() => setFailed(false)}>×</button>
      </div>
    );
  }
  if (number === null || number === done) return null;
  // The keyboard stays with the desktop.
  const keepFocus = (event: React.MouseEvent) => event.preventDefault();
  return (
    <div className="kdemo-toast" data-testid="kms-desktop-copy" role="status" aria-live="polite">
      Text copied in the desktop{pointerLocked && ". Press Esc to get your pointer"}
      <button type="button" className="kdemo-toast-action" onMouseDown={keepFocus}
        onClick={() => {
          setDone(number);
          copy().catch(() => setFailed(true));
        }}>Copy to your device</button>
      <button type="button" className="kdemo-toast-dismiss" aria-label="Dismiss" onMouseDown={keepFocus}
        onClick={() => setDone(number)}>×</button>
    </div>
  );
}
