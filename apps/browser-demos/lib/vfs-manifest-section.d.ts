declare module "*?manifest-section=mariadb-writable" {
  const entries: import("../../../tools/mkrootfs/src/manifest").ManifestEntry[];
  export default entries;
}
