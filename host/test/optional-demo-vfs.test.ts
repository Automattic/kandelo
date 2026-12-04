import { describe, expect, it, vi } from "vitest";
import {
  OPTIONAL_DEMO_VFS_PATHS,
  resolveOptionalDemoVfsUrl,
  type OptionalDemoVfsImage,
  type OptionalDemoVfsImporters,
} from "../../apps/browser-demos/pages/kandelo/kernel-host/optional-demo-vfs";

function importerMap(
  values: Partial<Record<OptionalDemoVfsImage, string>>,
  useFallback = false,
): {
  importers: OptionalDemoVfsImporters;
  calls: Record<OptionalDemoVfsImage, ReturnType<typeof vi.fn>>;
} {
  const calls = {
    wordpress: vi.fn(async () => values.wordpress ?? "/wordpress.kandelo-disk"),
    lamp: vi.fn(async () => values.lamp ?? "/lamp.kandelo-disk"),
  };
  const importers: OptionalDemoVfsImporters = {};
  for (const image of ["wordpress", "lamp"] as const) {
    const paths = OPTIONAL_DEMO_VFS_PATHS[image].relPaths;
    importers[paths[useFallback ? 1 : 0]] = calls[image];
  }
  return { importers, calls };
}

describe("optional demo VFS imports", () => {
  it.each([
    ["wordpress", "/selected-wordpress.kandelo-disk"],
    ["lamp", "/selected-lamp.kandelo-disk"],
  ] as const)("loads only the %s VFS importer when that demo is requested", async (
    image,
    expected,
  ) => {
    const { importers, calls } = importerMap({ [image]: expected });

    await expect(resolveOptionalDemoVfsUrl(image, importers)).resolves.toBe(expected);
    for (const candidate of ["wordpress", "lamp"] as const) {
      expect(calls[candidate]).toHaveBeenCalledTimes(candidate === image ? 1 : 0);
    }
  });

  it("does not invoke any importer until a demo asks for its VFS", () => {
    const { calls } = importerMap({});
    expect(calls.wordpress).not.toHaveBeenCalled();
    expect(calls.lamp).not.toHaveBeenCalled();
  });

  it("uses the fetched-binary importer when no local artifact exists", async () => {
    const { importers, calls } = importerMap(
      { wordpress: "/fetched-wordpress.kandelo-disk" },
      true,
    );
    await expect(resolveOptionalDemoVfsUrl("wordpress", importers)).resolves.toBe(
      "/fetched-wordpress.kandelo-disk",
    );
    expect(calls.wordpress).toHaveBeenCalledOnce();
    expect(calls.lamp).not.toHaveBeenCalled();
  });

  it("fails truthfully when the requested demo artifact is absent", async () => {
    const { importers, calls } = importerMap({});
    delete importers[OPTIONAL_DEMO_VFS_PATHS.lamp.relPaths[0]];

    await expect(resolveOptionalDemoVfsUrl("lamp", importers)).rejects.toThrow(
      "lamp.kandelo-disk is not built. Run: ./run.sh local-build",
    );
    expect(calls.lamp).not.toHaveBeenCalled();
    expect(calls.wordpress).not.toHaveBeenCalled();
  });

  it("prefers a local artifact without touching the fetched fallback", async () => {
    const local = vi.fn(async () => "/local-lamp.kandelo-disk");
    const fetched = vi.fn(async () => "/fetched-lamp.kandelo-disk");
    const [localPath, fetchedPath] = OPTIONAL_DEMO_VFS_PATHS.lamp.relPaths;

    await expect(resolveOptionalDemoVfsUrl("lamp", {
      [localPath]: local,
      [fetchedPath]: fetched,
    })).resolves.toBe("/local-lamp.kandelo-disk");
    expect(local).toHaveBeenCalledOnce();
    expect(fetched).not.toHaveBeenCalled();
  });
});
