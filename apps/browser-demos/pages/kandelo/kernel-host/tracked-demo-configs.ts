import redisDemoSource from "../../../../../packages/registry/redis-vfs/redis-demo.json?raw";
import webStackSource from "../../../../../packages/registry/web-stack-vfs/demo.json?raw";
import wordpressFamilySource from "../../../../../packages/registry/wordpress-family-vfs/demo.json?raw";
// The gallery LISTING's view of every first-party machine, aggregated from
// the tracked `*-demo.json` sources rather than from built images.
//
// Two rules this module exists to keep:
//
// 1. **Listing only, never boot.** `bootProfile` reads the machine it is
//    about to run from that image's own baked `/etc/kandelo/demo.json` and
//    from nothing else. This aggregate feeds the gallery's title/summary/
//    accent/glyph and nothing that decides what runs, so the two cannot
//    disagree in a way that changes behavior.
// 2. **A fresh worktree has zero `.kandelo-disk` files.** Aggregating the tracked
//    SOURCES is what lets the gallery list a machine whose image has not
//    been built yet (see gallery-roster.ts's availability model), instead of
//    silently dropping the entry or throwing at boot time.
//
// Sources are imported with `?raw` so the bytes travel through the same
// `parseKandeloDemoConfig` + `validateKandeloDemoConfig` pair the image
// builders and the boot path use. A malformed tracked file fails at module
// evaluation, loudly, rather than producing a half-populated gallery.

import {
  parseKandeloDemoConfig,
  validateKandeloDemoConfig,
  type KandeloDemoConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";

import shellDemoSource
  from "../../../../../packages/registry/shell/source-rootfs-shell-demo.json?raw";
import shellDemoProfilesSource
  from "../../../../../packages/registry/shell/source-rootfs-shell-demo-profiles.json?raw";
import nginxDemoSource
  from "../../../../../packages/registry/nginx/nginx-demo.json?raw";
import nginxPhpDemoSource
  from "../../../../../packages/registry/nginx/nginx-php-demo.json?raw";
import nginxPythonDemoSource
  from "../../../../../packages/registry/nginx-python-vfs/nginx-python-demo.json?raw";
import wordpressDemoSource
  from "../../../../../packages/registry/wordpress/wordpress-demo.json?raw";
import lampDemoSource
  from "../../../../../packages/registry/wordpress/lamp-demo.json?raw";
import rubyTodoDemoSource
  from "../../../../../packages/registry/ruby/ruby-todo-demo.json?raw";

function parseTracked(source: string, label: string): KandeloDemoConfig {
  const config = parseKandeloDemoConfig(source);
  if (config === null) {
    throw new Error(`${label} has an unsupported demo-config version`);
  }
  validateKandeloDemoConfig(config);
  return config;
}

/**
 * The shell's listing identities: the base document with the profiles the
 * overlay adds. The shell image is the one COMPOSED image, so no single
 * tracked file is its `/etc/kandelo/demo.json`. The shell build
 * (tools/xtask/src/vfs_image_build/shell_demo.rs) is the only authority on
 * how the two compose and refuses an overlay that breaks its rules; the
 * listing only needs each profile's identity, so it takes the union and
 * leaves enforcement to the build.
 */
function shellListingConfig(
  base: KandeloDemoConfig,
  overlay: KandeloDemoConfig,
): KandeloDemoConfig {
  // The base's profiles in their order, then the ones the overlay adds.
  const profiles = { ...(base.profiles ?? {}) };
  for (const [id, profile] of Object.entries(overlay.profiles ?? {})) {
    if (!Object.hasOwn(profiles, id)) profiles[id] = profile;
  }
  const listing: KandeloDemoConfig = { ...base, profiles };
  validateKandeloDemoConfig(listing);
  return listing;
}

/**
 * Tracked machine metadata by VFS product id — the same ids the gallery
 * roster names. A product missing from this map simply has no tracked
 * listing content; `resolveEntryAvailability` reports that as an
 * unresolvable product rather than the caller inventing a machine.
 */
export const TRACKED_DEMO_CONFIG_BY_PRODUCT: Readonly<
  Record<string, KandeloDemoConfig>
> = Object.freeze({
  "browser-web-stack": parseTracked(webStackSource, "web-stack-vfs/demo.json"),
  "browser-wordpress-family": parseTracked(wordpressFamilySource, "wordpress-family-vfs/demo.json"),
  "browser-redis": parseTracked(redisDemoSource, "redis-demo.json"),
  "browser-main-shell": shellListingConfig(
    parseTracked(shellDemoSource, "source-rootfs-shell-demo.json"),
    parseTracked(
      shellDemoProfilesSource,
      "source-rootfs-shell-demo-profiles.json",
    ),
  ),
  "browser-nginx": parseTracked(nginxDemoSource, "nginx-demo.json"),
  "browser-nginx-php": parseTracked(nginxPhpDemoSource, "nginx-php-demo.json"),
  "browser-nginx-python": parseTracked(
    nginxPythonDemoSource,
    "nginx-python-demo.json",
  ),
  "browser-wordpress": parseTracked(wordpressDemoSource, "wordpress-demo.json"),
  "browser-lamp": parseTracked(lampDemoSource, "lamp-demo.json"),
  "browser-ruby-todo": parseTracked(rubyTodoDemoSource, "ruby-todo-demo.json"),
});
