import { readFileSync } from "node:fs";

const database = readFileSync(new URL("../../../images/rootfs/etc/group", import.meta.url), "utf8");

/** The ID that the base rootfs gives to group `name`. */
function groupId(name: string): number {
  const line = database.split("\n").find((entry) => entry.startsWith(`${name}:`));
  if (!line) throw new Error(`images/rootfs/etc/group has no group ${name}`);
  return Number(line.split(":")[2]);
}

/** May open the keyboard, the pointer and the clipboard. */
export const INPUT_GROUP = groupId("input");
/** May open the sound: `/dev/dsp`. */
export const AUDIO_GROUP = groupId("audio");
/** May open the screen: `/dev/fb0` and `/dev/dri/card0`. */
export const VIDEO_GROUP = groupId("video");

/**
 * The groups that `login` gives the ordinary account for a program with a
 * screen or sound. A test that starts one with `spawn` has to say them.
 */
export const DEVICE_GROUPS = [INPUT_GROUP, AUDIO_GROUP, VIDEO_GROUP];
