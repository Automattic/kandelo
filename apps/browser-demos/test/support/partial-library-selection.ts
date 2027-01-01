import { isPartialImageRequest, parsePartialImageManifest, PARTIAL_IMAGE_ROUTE } from "../../vite/dev-partial-image.ts";

export function partialLibrarySelection(
  profileId: string,
  pageUrl: string,
  manifestText: string | undefined,
  preparedUrlsText: string | undefined,
): { imageId: string; imageUrl: string; sha256: string; bytes: number } | null {
  if (manifestText === undefined) return null;
  if (preparedUrlsText === undefined) throw new Error("partial Library opt-in requires KANDELO_TEST_COMPUTER_URLS");
  const manifest = parsePartialImageManifest(manifestText);
  if (!manifest.activities.includes(profileId)
      || manifest.excludedActivities.some(entry => entry.profile === profileId)) {
    throw new Error(`partial Library manifest does not admit profile ${profileId}`);
  }
  const prepared: unknown = JSON.parse(preparedUrlsText);
  if (typeof prepared !== "object" || prepared === null || Array.isArray(prepared)
      || !(profileId in prepared)) throw new Error(`prepared computer URLs lack profile ${profileId}`);
  const selected = Object.getOwnPropertyDescriptor(prepared, profileId)?.value;
  if (typeof selected !== "string") throw new Error(`invalid prepared computer URL for ${profileId}`);
  const computer = new URL(selected), page = new URL(pageUrl);
  if (!/^https?:$/.test(computer.protocol) || computer.origin !== page.origin
      || computer.searchParams.get("profile") !== profileId || !computer.searchParams.get("vfs")) {
    throw new Error(`invalid prepared computer URL for ${profileId}`);
  }
  const image = new URL(computer.searchParams.get("vfs")!, computer);
  // An opt-in may select only the actual dev-partial route. Otherwise an
  // absent partial row could silently turn this run into canonical evidence.
  const routeStart = image.pathname.lastIndexOf(`/${PARTIAL_IMAGE_ROUTE}`);
  if (image.origin !== page.origin || routeStart < 0
      || !isPartialImageRequest(image.pathname, image.pathname.slice(0, routeStart + 1))
      || image.search || image.hash || image.username || image.password) {
    throw new Error(`prepared image is not the partial route for ${profileId}`);
  }
  return { imageId: `partial-${manifest.image}`, imageUrl: image.href,
    sha256: manifest.sha256, bytes: manifest.bytes };
}
