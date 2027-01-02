// Which gallery row is the computer currently running.
//
// Extracted from Gallery.tsx so it can be tested without mounting React.

import type {
  BootDescriptor,
  GalleryItem,
} from "../../../../../web-libs/kandelo-session/src/kernel-host";

/**
 * Whether `item` is the computer the descriptor describes.
 *
 * A VFS image can declare several computers — `browser-main-shell` alone backs
 * shell, node, doom, quake, modeset, sdl2, wayland, omarchy and scummvm — so
 * sharing an image URL does NOT make a row current. Identity is the computer,
 * not the bytes.
 *
 * Two signals carry it. Once the image has been read, the descriptor's own id
 * is the booted computer's profile id (`descriptorForComputer`), which settles
 * it. Before that, `&profile=` from the URL is the only thing that names a
 * computer, so it decides. With neither, nothing is claimed rather than
 * guessing at one of the image's computers.
 */
export function galleryItemMatchesCurrent(
  item: GalleryItem,
  descriptor: BootDescriptor,
  descriptorVfsImageUrl: string | null,
  requestedProfileId: string | null,
): boolean {
  if (item.id === descriptor.id) return true;
  if (
    item.vfsImageUrl === undefined ||
    descriptorVfsImageUrl === null ||
    item.vfsImageUrl !== descriptorVfsImageUrl
  ) {
    return false;
  }
  return requestedProfileId !== null && item.id === requestedProfileId;
}
