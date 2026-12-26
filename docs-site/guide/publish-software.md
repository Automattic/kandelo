# Publish Software For Kandelo

::: warning API stability
The package-source layout is still evolving. Pin the Kandelo ref you build against and expect to update package recipes after ABI changes.
:::

There are two useful ways to publish browser-bootable Kandelo software:

1. host a direct `.vfs` or `.kandelo-disk` image and share a `?vfs=` URL;
2. publish a package-source repository with the recipes that build it.

Use direct VFS links to launch images in the demo app. Use package sources when
you want others to build your software themselves, or when several packages
belong together. A package source holds recipes, not built packages: people
build them from source in their own Kandelo checkout.

## Direct VFS URL

Host an image somewhere the Kandelo UI can fetch:

```text
https://example.com/images/site.kandelo-disk
```

Then share:

```text
https://automattic.github.io/kandelo/?vfs=https://example.com/images/site.kandelo-disk
```

The image host should serve CORS or compatible cross-origin resource policy headers because Kandelo runs in a cross-origin-isolated page.

## Package Source Repository

A package source is a repository that owns package recipes and VFS image recipes outside the main Kandelo repository.

Recommended layout:

```text
README.md
packages.txt
packages/
  <name>/
    package.toml
    build.toml
    build-<name>.sh
    patches/
```

Use package sources for:

- language runtimes;
- large VFS images;
- software that is too large, slow, experimental, or domain-specific for the main Kandelo CI.

The [package source reference](https://github.com/Automattic/kandelo/blob/main/docs/package-sources.md)
covers the recipe files and how to build a package source in a Kandelo
checkout.

## Test A Published Image

Publish the image and open its direct `?vfs=` URL in the demo app.

## ABI Bumps

VFS images that contain Kandelo ABI-bound Wasm programs should declare `kernelAbi` metadata. When Kandelo's ABI changes:

1. update package `kernel_abi` fields;
2. rebuild packages and VFS images against the new Kandelo ref;
3. publish the rebuilt images and test them through a direct `?vfs=` URL.
