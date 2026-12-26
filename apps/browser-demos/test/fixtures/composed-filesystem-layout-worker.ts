// Keep the image writer and inspection buffers in a disposable worker, just
// like production composition. The test page receives metadata only.
import { composeKandeloImage } from "../../pages/kandelo/kernel-host/image-composer";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../../../../images/vfs/scripts/filesystem-layout";
import { MARIADB_DATA_DIRS } from "../../lib/init/mariadb-image-layout";

self.onmessage = async ({ data }: MessageEvent<{ imageUrl: string }>) => {
  try {
    const response = await fetch(data.imageUrl);
    if (!response.ok) throw new Error(`Image fetch failed: ${response.status}`);
    const composed = await composeKandeloImage({
      imageBytes: new Uint8Array(await response.arrayBuffer()),
      maxVfsByteLength: 768 * 1024 * 1024,
      imageLabel: "FHS composition regression",
      requestedProfileId: null,
      requestedProfileSource: null,
      descriptor: { version: 1, boot: { inputs: [] } } as never,
    }, () => {});
    const fs = KandeloImageFs.create();
    fs.loadImage(composed.imageBytes);
    assertKandeloFilesystemLayout(fs);
    const text = (path: string) => new TextDecoder().decode(fs.readFile(path));
    const optional = (path: string) =>
      fs.readDirNames(path.slice(0, path.lastIndexOf("/"))).includes(path.slice(path.lastIndexOf("/") + 1)) ? text(path) : null;
    self.postMessage({
      profile: composed.profileId,
      helper: fs.stat("/usr/libexec/kandelo/mariadb-ready"),
      helperSource: text("/usr/libexec/kandelo/mariadb-ready"),
      service: text("/etc/dinit.d/mariadb-ready"),
      phpFpm: text("/etc/dinit.d/php-fpm"),
      sqliteSite: optional("/etc/dinit.d/wordpress-sqlite"),
      mariadbSite: optional("/etc/dinit.d/wordpress-mariadb"),
      directories: MARIADB_DATA_DIRS.map(path => ({ path, ...fs.stat(path) })),
    });
  } catch (error) {
    self.postMessage({ error: String(error) });
  }
};
