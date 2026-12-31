/** The starts of host/test/fixtures/spawn-groups.c that both hosts try, with
 * the user and the groups that the program has then. */
export const STARTS = [
  { options: { uid: 1000, gid: 1000, groups: [23, 44] }, has: "1000:1000 23 44" },
  // Nothing says which groups user 1000 has, so it has none.
  { options: { uid: 1000, gid: 1000 }, has: "1000:1000" },
  { options: { uid: 1000, gid: 1000, groups: [] }, has: "1000:1000" },
  { options: { groups: [7] }, has: "0:0 7" },
];

/** What no program can be started with. */
export const REFUSED = [
  { groups: Array.from({ length: 33 }, (_, index) => index) },
  { groups: [0xffff_ffff] },
  { groups: [-1] },
  { groups: [1.5] },
  { groups: [Number.NaN] },
  { uid: Number.NaN },
  { gid: 2 ** 32 },
];

export const output = (has: string): string => `first ${has}\nchild ${has}\n`;
