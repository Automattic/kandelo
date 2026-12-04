import * as React from "react";
import { DISK_IMAGE_EXTENSIONS, isDiskImageFilename } from "../../../../../web-libs/kandelo-session/src/disk-image-name";
import { useDialogDismiss } from "./use-dialog-dismiss";

export function VfsImageImportDialog({ importImage, onClose }: {
  importImage: (source: File | string) => Promise<void>;
  onClose: () => void;
}) {
  const dialog = React.useRef<HTMLDialogElement>(null);
  const input = React.useRef<HTMLInputElement>(null);
  const [file, setFile] = React.useState<File | null>(null);
  const [url, setUrl] = React.useState("");
  const [dragging, setDragging] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const { close, ...dismiss } = useDialogDismiss(dialog, onClose, !busy);
  React.useEffect(() => { dialog.current?.showModal(); }, []);

  function selectFiles(files: FileList) {
    if (busy || files.length === 0) return;
    setFile(null);
    setUrl("");
    if (files.length !== 1) {
      setError("Choose one disk image at a time.");
    } else if (!isDiskImageFilename(files[0].name)) {
      setError("Choose a .kandelo-disk, .vfs, or .vfs.zst file.");
    } else {
      setError(null);
      setFile(files[0]);
    }
  }

  return <dialog ref={dialog} className="khelp-dialog kexport-dialog" aria-labelledby="kimage-import-title" {...dismiss}>
    <header className="kpopin-heading">
      <h2 id="kimage-import-title">Import disk image</h2>
      <button type="button" className="kshare-x" aria-label="Close" onClick={close} disabled={busy}>×</button>
    </header>
    <p>Start a new temporary computer from a disk image.</p>
    <form onSubmit={async event => {
      event.preventDefault();
      const source = file ?? url.trim();
      if (!source || busy) return;
      setBusy(true);
      setError(null);
      try {
        await importImage(source);
        onClose();
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
        setBusy(false);
      }
    }}>
      <input ref={input} type="file" accept={DISK_IMAGE_EXTENSIONS.join(",")} aria-label="Disk image file" hidden onChange={event => {
        if (event.currentTarget.files) selectFiles(event.currentTarget.files);
        event.currentTarget.value = "";
      }} />
      <button type="button" className="kimage-import-drop" data-dragging={dragging || undefined} disabled={busy}
        onClick={() => input.current?.click()}
        onDragOver={event => {
          if (!event.dataTransfer.types.includes("Files")) return;
          event.preventDefault();
          event.dataTransfer.dropEffect = busy ? "none" : "copy";
          setDragging(!busy);
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={event => {
          event.preventDefault();
          setDragging(false);
          selectFiles(event.dataTransfer.files);
        }}>
        Drop a disk image here or choose a file
      </button>
      <p className="kimage-import-filename">{file?.name ?? "Kandelo disk (.kandelo-disk), .vfs, or .vfs.zst"}</p>
      <label className="kimage-import-url">
        Or enter a disk image URL
        <input type="url" placeholder="https://example.com/computer.kandelo-disk" value={url} disabled={busy}
          autoCapitalize="none" spellCheck={false} onChange={event => {
            setUrl(event.currentTarget.value);
            setFile(null);
            setError(null);
          }} />
      </label>
      {error && <p role="alert">{error}</p>}
      {busy && <p role="status">Importing disk image and starting computer…</p>}
      <footer className="kexport-actions">
        <button type="submit" className="kshare-btn kshare-btn-primary" disabled={busy || (!file && !url.trim())}>Import and boot</button>
      </footer>
    </form>
  </dialog>;
}
