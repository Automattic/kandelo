import * as React from "react";
import { useProgramsOfOtherVersion } from "../kernel-host/react";

/** Stands where a computer's screen would be, if the kernel refused its programs because they
 * were built for another version of Kandelo. */
export const OtherVersionNotice: React.FC<{ saved: boolean; onExportFiles: () => void; onOpenLibrary: () => void }> = ({ saved, onExportFiles, onOpenLibrary }) => {
  if (!useProgramsOfOtherVersion()) return null;
  return (
    <section className="kother-version" role="alert" aria-labelledby="kother-version-title">
      <h2 id="kother-version-title">This computer was made with another version of Kandelo</h2>
      <p>
        Its programs cannot run in this version. {saved ? "Your files are safe on this device." : "Your files are still here."}
        {" "}You can export them and use them in a new computer.
      </p>
      <div className="kservices-actions">
        <button type="button" className="kshare-btn" onClick={onOpenLibrary}>Open Library</button>
        <button type="button" className="kshare-btn kshare-btn-primary" onClick={onExportFiles}>Export files…</button>
      </div>
    </section>
  );
};
