/** Resolve one image-owned relative lazy asset without rewriting absolute URLs. */
export function resolveLazyUrl(base: string, url: string): string {
  if (/^[a-z][a-z0-9+.-]*:/i.test(url)) return url;
  const directory = base.replace(/\/?$/, "/");
  if (/^https?:\/\//i.test(directory)) return new URL(url, directory).href;
  return url.startsWith("/") ? url : directory + url;
}
