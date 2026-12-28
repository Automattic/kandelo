import * as React from "react";
import { useDiskStorage } from "../kernel-host/react";

/** Says that a saved computer's disk is short of storage. It stays until that changes or somebody closes it. */
export const DiskStorageNotice: React.FC<{ onOpenLibrary: () => void }> = ({ onOpenLibrary }) => {
  const left = useDiskStorage();
  const [closed, setClosed] = React.useState(false);
  React.useEffect(() => setClosed(false), [left]);
  if (left === "enough" || closed) return null;
  const full = left === "full";
  return (
    <aside className="kdownload-toasts" aria-label="Storage">
      <div className={`kdownload-toast${full ? " kdownload-toast-error" : ""}`} role={full ? "alert" : "status"}
        data-testid="disk-storage-notice" data-left={left}>
        <div className="kdownload-toast-top">
          <span className="kdownload-toast-title">{full ? "Storage is full" : "Storage is running low"}</span>
          <button type="button" className="kpcm-audio-enable" onClick={onOpenLibrary}>Open Library</button>
          <button type="button" className="kdownload-toast-close" aria-label="Dismiss storage notice" onClick={() => setClosed(true)}>
            <svg width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth="1.6">
              <path d="M3 3l6 6" />
              <path d="M9 3 3 9" />
            </svg>
          </button>
        </div>
        <div className="kdisk-storage-detail">
          {full
            ? "This computer could not save a change. "
            : "This computer's disk will soon be full. "}
          Computers you no longer need can be deleted in the Library.
        </div>
      </div>
    </aside>
  );
};
