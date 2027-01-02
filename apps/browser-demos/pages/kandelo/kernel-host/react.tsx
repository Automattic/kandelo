// React glue around the ActiveComputer interface. The Kandelo UI's only
// dependency on the host is via these hooks — never reach for kernel
// objects directly inside a component.
//
// Provider lives at the App root; every pane downstream reads through
// `useActiveComputer()`. Status/dmesg/snapshot hooks subscribe + manage their
// own state buckets so components only re-render when their slice changes.

import * as React from "react";
import type {
  ActiveComputer, ComputerStatus, DmesgLine, Snapshot, WebPreviewState, DemoPresentation,
  SurfaceAvailability, GalleryItem, GalleryTab, LazyDownloadEvent, LazyDownloadSummary,
  ComputerProgress, DiskStorage,
} from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { visibleLazyDownloadSummaries } from "../../../../../web-libs/kandelo-session/src/lazy-download";
import type {
  DemoDockActionConfig,
  DemoGuideConfig,
  DemoExchangeConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";
import type {
  ExchangeBatchView,
  ExchangeConsumerStateView,
  ExchangeOutputView,
} from "../../../../../web-libs/kandelo-session/src/exchange-session";

const ActiveComputerContext = React.createContext<ActiveComputer | null>(null);
const LAZY_DOWNLOAD_COMPLETE_VISIBLE_MS = 2400;

export const ActiveComputerProvider: React.FC<{
  host: ActiveComputer;
  children: React.ReactNode;
}> = ({ host, children }) =>
  <ActiveComputerContext.Provider value={host}>{children}</ActiveComputerContext.Provider>;

export function useActiveComputer(): ActiveComputer {
  const host = React.useContext(ActiveComputerContext);
  if (!host) {
    throw new Error("useActiveComputer() called outside <ActiveComputerProvider>");
  }
  return host;
}

/** Explicitly remove a logical terminal in response to a user UI action. */
export function useRemovePty(): (path: string) => void {
  const host = useActiveComputer();
  return React.useCallback((path: string) => host.removePty(path), [host]);
}

export function useStatus(): ComputerStatus {
  const host = useActiveComputer();
  const [s, setS] = React.useState<ComputerStatus>(() => host.getStatus());
  React.useEffect(() => host.subscribeStatus(setS), [host]);
  return s;
}

export function useDmesg(): DmesgLine[] {
  const host = useActiveComputer();
  const [lines, setLines] = React.useState<DmesgLine[]>(() => host.dmesgHistory());
  React.useEffect(() => {
    setLines(host.dmesgHistory());
    return host.subscribeDmesg((line) => {
      setLines((prev) => [...prev, line]);
    });
  }, [host]);
  return lines;
}

/**
 * Boot-time VFS image progress for the boot screen.
 *
 * Seeds from the getter because the boot may already be under way by the time
 * this component mounts — an eager image starts loading at module load.
 */
export function useComputerProgress(): ComputerProgress | null {
  const host = useActiveComputer();
  const [progress, setProgress] = React.useState<ComputerProgress | null>(() =>
    host.getComputerProgress()
  );
  React.useEffect(() => {
    setProgress(host.getComputerProgress());
    return host.subscribeComputerProgress(setProgress);
  }, [host]);
  return progress;
}

type VisibleLazyDownload = LazyDownloadEvent & { notificationGeneration: number };

export function useLazyDownloads(): VisibleLazyDownload[] {
  const host = useActiveComputer();
  const generation = React.useRef(0);
  const [items, setItems] = React.useState<VisibleLazyDownload[]>([]);

  React.useEffect(() => {
    generation.current++;
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const notice = (event: LazyDownloadEvent): VisibleLazyDownload =>
      ({ ...event, notificationGeneration: generation.current });
    const sortEvents = (events: Iterable<VisibleLazyDownload>) =>
      Array.from(events).sort((a, b) => Number(b.status === "error") - Number(a.status === "error") || b.t - a.t);

    setItems(visibleLazyDownloadSummaries(host.lazyDownloadSummaries()).map(notice));

    const applyEvent = (event: LazyDownloadEvent) => {
      const latest = host.lazyDownloadSummaries().find(({ id }) => id === event.id)
        ?? event;
      const existingTimer = timers.get(latest.id);
      if (existingTimer) {
        clearTimeout(existingTimer);
        timers.delete(latest.id);
      }

      const incoming = notice(latest);
      setItems((prev) => {
        const next = new Map(prev.map((item) => [item.id, item]));
        next.set(latest.id, incoming);
        return sortEvents(next.values());
      });

      // A successful transfer may fade; an unresolved failure is not a timed
      // notification. Its VFS data may still be unavailable to running clients.
      if (latest.status === "complete") {
        const timer = setTimeout(() => {
          timers.delete(latest.id);
          setItems((prev) => prev.filter((item) => item.id !== latest.id ||
            item.notificationGeneration !== incoming.notificationGeneration));
        }, LAZY_DOWNLOAD_COMPLETE_VISIBLE_MS);
        timers.set(latest.id, timer);
      }
    };

    const off = host.subscribeLazyDownloads(applyEvent);
    const offSummaries = host.subscribeLazyDownloadSummaries(() => {
      if (host.lazyDownloadSummaries().length !== 0) return;
      // WHY: persistent failures belong to this computer's asset state. A new
      // boot clears that authoritative state without a raw transfer event;
      // carrying the old error forward would falsely accuse the replacement.
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
      // A replacement can fail before React paints the empty snapshot. Its
      // counters may restart, so acknowledgements also need this owner epoch.
      generation.current++;
      setItems([]);
    });
    return () => {
      off();
      offSummaries();
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
    };
  }, [host]);

  return items;
}

export function useLazyDownloadSummaries(): LazyDownloadSummary[] {
  const host = useActiveComputer();
  const [items, setItems] = React.useState<LazyDownloadSummary[]>(() =>
    host.lazyDownloadSummaries()
  );

  React.useEffect(() => {
    setItems(host.lazyDownloadSummaries());
    return host.subscribeLazyDownloadSummaries(() => {
      setItems(host.lazyDownloadSummaries());
    });
  }, [host]);

  return items;
}

export function useDiskStorage(): DiskStorage {
  const host = useActiveComputer();
  return React.useSyncExternalStore(
    React.useCallback((changed) => host.subscribeDiskStorage(changed), [host]),
    () => host.getDiskStorage(),
  );
}

export function useProgramsOfOtherVersion(): boolean {
  const host = useActiveComputer();
  return React.useSyncExternalStore(
    React.useCallback((changed) => host.subscribeProgramsOfOtherVersion(changed), [host]),
    () => host.getProgramsOfOtherVersion(),
  );
}

/**
 * Re-runs `host.snapshot()` whenever status changes. Returns null until the
 * first snapshot resolves.
 */
export function useSnapshot(): Snapshot | null {
  const host = useActiveComputer();
  const status = useStatus();
  const [snap, setSnap] = React.useState<Snapshot | null>(null);
  React.useEffect(() => {
    let cancelled = false;
    void host.snapshot().then((s) => { if (!cancelled) setSnap(s); }).catch(() => {});
    return () => { cancelled = true; };
  }, [host, status]);
  return snap;
}

export function useWebPreview(): WebPreviewState | null {
  const host = useActiveComputer();
  const status = useStatus();
  const [state, setState] = React.useState<WebPreviewState | null>(() => host.getWebPreview());
  React.useEffect(() => {
    setState(host.getWebPreview());
    return host.subscribeWebPreview(setState);
  }, [host, status]);
  return state;
}

export function usePresentation(): DemoPresentation {
  const host = useActiveComputer();
  const [state, setState] = React.useState<DemoPresentation>(() => host.getPresentation());
  React.useEffect(() => {
    setState(host.getPresentation());
    return host.subscribePresentation(setState);
  }, [host]);
  return state;
}

export function useSurfaceAvailability(): SurfaceAvailability {
  const host = useActiveComputer();
  const [state, setState] = React.useState<SurfaceAvailability>(() => host.getSurfaceAvailability());
  React.useEffect(() => {
    setState(host.getSurfaceAvailability());
    return host.subscribeSurfaceAvailability(setState);
  }, [host]);
  return state;
}

export function useDemoGuide(): DemoGuideConfig | null {
  const host = useActiveComputer();
  const [state, setState] = React.useState<DemoGuideConfig | null>(() => host.getDemoGuide());
  React.useEffect(() => {
    setState(host.getDemoGuide());
    return host.subscribeDemoGuide(setState);
  }, [host]);
  return state;
}

/** The image's exchange presentation hints (picker label and filter). */
export function useDemoExchange(): DemoExchangeConfig | null {
  const host = useActiveComputer();
  const [state, setState] = React.useState<DemoExchangeConfig | null>(() => host.getDemoExchange());
  React.useEffect(() => {
    setState(host.getDemoExchange());
    return host.subscribeDemoExchange(setState);
  }, [host]);
  return state;
}

/** Kandelo exchange: whether and how the computer accepts files. */
export function useExchangeConsumer(): ExchangeConsumerStateView | null {
  const host = useActiveComputer();
  const [state, setState] = React.useState(() => host.getExchange().consumer);
  React.useEffect(() => {
    const exchange = host.getExchange();
    setState(exchange.consumer);
    return exchange.subscribeConsumer(setState);
  }, [host]);
  return state;
}

/** Kandelo exchange: offered batches, for the drop toasts. */
export function useExchangeBatches(): readonly ExchangeBatchView[] {
  const host = useActiveComputer();
  const [state, setState] = React.useState(() => host.getExchange().batches);
  React.useEffect(() => {
    const exchange = host.getExchange();
    setState(exchange.batches);
    return exchange.subscribeBatches(setState);
  }, [host]);
  return state;
}

/** Kandelo exchange: outputs waiting in the tray. */
export function useExchangeOutputs(): readonly ExchangeOutputView[] {
  const host = useActiveComputer();
  const [state, setState] = React.useState(() => host.getExchange().outputs);
  React.useEffect(() => {
    const exchange = host.getExchange();
    setState(exchange.outputs);
    return exchange.subscribeOutputs(setState);
  }, [host]);
  return state;
}

export function useDemoDockActions(): DemoDockActionConfig[] {
  const host = useActiveComputer();
  const [state, setState] = React.useState<DemoDockActionConfig[]>(() => host.getDemoDockActions());
  React.useEffect(() => {
    setState(host.getDemoDockActions());
    return host.subscribeDemoDockActions(setState);
  }, [host]);
  return state;
}

export function useGalleryItems(tab: GalleryTab = "presets"): {
  items: GalleryItem[];
  loading: boolean;
} {
  const host = useActiveComputer();
  const [items, setItems] = React.useState<GalleryItem[]>([]);
  const [loading, setLoading] = React.useState(true);

  React.useEffect(() => {
    let cancelled = false;
    const load = () => {
      setLoading(true);
      void host.galleryQuery({ tab }).then(
        (result) => {
          if (cancelled) return;
          setItems(result);
          setLoading(false);
        },
        () => {
          if (cancelled) return;
          setItems([]);
          setLoading(false);
        },
      );
    };
    load();
    const off = host.subscribeGallery(load);
    return () => {
      cancelled = true;
      off();
    };
  }, [host, tab]);

  return { items, loading };
}
