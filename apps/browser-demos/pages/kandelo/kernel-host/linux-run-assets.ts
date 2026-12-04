declare const __KANDELO_LINUX_RUN_RELEASE__: string | null;

const release = __KANDELO_LINUX_RUN_RELEASE__;
const base = import.meta.env.BASE_URL;

export const linuxRunSources = release === null ? undefined : base + release + "source/";

export function linuxRunAssets(location: Location): URL | undefined {
  if (release !== null) return new URL(base + release, location.origin);
  if (import.meta.env.DEV && new URLSearchParams(location.search).get("linuxRun") === "1") {
    return new URL(base + "__kandelo_linux_run/", location.origin);
  }
}
