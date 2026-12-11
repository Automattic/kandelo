import * as React from "react";
import type { BootableImageArtifact, KernelHost } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import type { StagedRootfsImageProgress } from "../../../../../host/src/vfs/staged-rootfs-image";
import { useDialogDismiss } from "./use-dialog-dismiss";

export function useBootableImageExport(host: KernelHost) {
  const [open, setOpen] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [progress, setProgress] = React.useState<StagedRootfsImageProgress>();
  const [artifact, setArtifact] = React.useState<BootableImageArtifact>();
  const [error, setError] = React.useState("");
  const retained = React.useRef<BootableImageArtifact | undefined>(undefined);
  const pending = React.useRef<AbortController | undefined>(undefined);
  const savingFile = React.useRef(false);

  function dismiss() {
    setOpen(false);
    setArtifact(undefined);
    const previous = retained.current;
    retained.current = undefined;
    void previous?.release().catch(() => {});
  }

  React.useEffect(() => () => {
    pending.current?.abort();
    void retained.current?.release().catch(() => {});
    retained.current = undefined;
  }, [host]);

  async function start(signal?: AbortSignal) {
    signal?.throwIfAborted();
    if (pending.current) throw new Error("An image export is already in progress");
    if (savingFile.current) throw new Error("The current export is being saved");
    const operation = new AbortController();
    pending.current = operation;
    setOpen(true);
    setBusy(true);
    setError("");
    setProgress(undefined);
    try {
      const result = await host.exportBootableImage(setProgress);
      if (operation.signal.aborted || signal?.aborted) {
        await result.release();
        throw signal?.reason ?? operation.signal.reason;
      }
      void retained.current?.release().catch(() => {});
      retained.current = result;
      setArtifact(result);
      return { name: result.name, bytes: result.file.size, sha256: result.sha256, downloadReady: true };
    } catch (cause) {
      if (!operation.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
      throw cause;
    } finally {
      pending.current = undefined;
      if (!operation.signal.aborted) setBusy(false);
    }
  }

  function downloaded() {
    retained.current = undefined;
    dismiss();
  }

  function updateSaving(value: boolean) {
    savingFile.current = value;
    setSaving(value);
  }

  return { open, busy, saving, progress, artifact, error, start, dismiss, downloaded, updateSaving };
}

type ImageExport = ReturnType<typeof useBootableImageExport>;
type SaveFilePicker = (options: { suggestedName: string }) => Promise<{ createWritable(): Promise<WritableStream> }>;

export function BootableImageExportDialog({ image }: { image: ImageExport }) {
  const dialog = React.useRef<HTMLDialogElement>(null);
  const [saveError, setSaveError] = React.useState("");
  const saving = image.saving;
  const { close, ...dismiss } = useDialogDismiss(dialog, image.dismiss, !image.busy && !saving);
  React.useEffect(() => { dialog.current?.showModal(); }, []);
  const save = async () => {
    const artifact = image.artifact;
    if (!artifact) return;
    image.updateSaving(true);
    setSaveError("");
    try {
      const picker = (window as unknown as { showSaveFilePicker?: SaveFilePicker }).showSaveFilePicker;
      if (picker) {
        const handle = await picker({ suggestedName: artifact.name });
        await artifact.file.stream().pipeTo(await handle.createWritable());
        close();
      } else {
        const url = URL.createObjectURL(artifact.file);
        const link = document.createElement("a");
        link.href = url;
        link.download = artifact.name;
        link.click();
        // A browser download may still be reading the file after the dialog closes.
        setTimeout(() => {
          URL.revokeObjectURL(url);
          void artifact.release().catch(() => {});
        }, 60_000);
        image.downloaded();
      }
    } catch (cause) {
      if (!(cause instanceof DOMException && cause.name === "AbortError")) {
        setSaveError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      image.updateSaving(false);
    }
  };
  const progress = image.progress;
  return <dialog ref={dialog} className="khelp-dialog kexport-dialog" aria-labelledby="kimage-export-title" {...dismiss}>
    <header className="kpopin-heading">
      <h2 id="kimage-export-title">Export disk image</h2>
      <button type="button" className="kshare-x" aria-label="Close" disabled={image.busy || saving} onClick={close}>×</button>
    </header>
    <p>Save a bootable copy of this computer’s filesystem as a Kandelo disk (.kandelo-disk).</p>
    {image.busy && <div role="status">
      <p>{progress?.phase === "verifying" ? "Verifying the staged image…" : "Capturing the root filesystem…"}</p>
      <progress aria-label="Image export progress" max={progress?.total} value={progress?.total ? progress.completed : undefined} />
    </div>}
    {image.artifact && !image.busy && <p>{image.artifact.name} · {image.artifact.file.size.toLocaleString()} bytes</p>}
    {(image.error || saveError) && <p role="alert">{image.error || saveError}</p>}
    <footer className="kexport-actions">
      <button type="button" className="kshare-btn kshare-btn-primary" disabled={!image.artifact || image.busy || saving} onClick={() => void save()}>Save image</button>
    </footer>
  </dialog>;
}
