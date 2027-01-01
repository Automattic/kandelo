// One centred, full-page overlay for a whole computer switch: teardown of the
// outgoing computer, then the incoming computer's image load.
//
// Centred on purpose. The bar this replaces rendered inside the primary
// surface slot, so it appeared in whatever pane happened to be mounted and
// read as a stray element in a left-hand column. A computer switch is a
// whole-page event and has to look like one.

import * as React from "react";

import { useComputerProgress } from "../kernel-host/react";
import { formatComputerProgress, isComputerProgressBlocking } from "./computer-progress-format";

export const ComputerProgressOverlay: React.FC = () => {
  const progress = useComputerProgress();
  if (progress === null || !isComputerProgressBlocking(progress)) return null;

  const rows = [formatComputerProgress(progress)];
  if (progress.decompression !== undefined) {
    rows.push({
      ...formatComputerProgress({ ...progress.decompression, phase: "image", label: progress.label, unit: "bytes" }),
      headline: `Decompressing ${progress.label}`,
    });
  }

  return (
    <div
      className={`kmprogress-overlay kmprogress-${progress.status}`}
      role="status"
      aria-live="polite"
    >
      <div className="kmprogress-card">
        {rows.map(({ headline, detail, percent, valueText }) => (
          <div className="kmprogress-row" key={headline}>
            <div className="kmprogress-headline">{headline}</div>
            <div
              className={`kmprogress-bar${percent === null ? " indeterminate" : ""}`}
              role="progressbar"
              aria-label={headline}
              {...(percent === null
                ? { "aria-valuetext": valueText }
                : {
                  "aria-valuenow": Math.round(percent),
                  "aria-valuemin": 0,
                  "aria-valuemax": 100,
                  "aria-valuetext": valueText,
                })}
            >
              <span style={{ width: percent === null ? "44%" : `${percent}%` }} />
            </div>
            <div className="kmprogress-detail">{detail}</div>
          </div>
        ))}
      </div>
    </div>
  );
};
