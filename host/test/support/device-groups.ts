import { DEVICE_GROUPS as GROUPS } from "../../src/generated/abi";

/** May open the keyboard, the pointer and the clipboard. */
export const INPUT_GROUP = GROUPS.input;
/** May open the sound: `/dev/dsp`. */
export const AUDIO_GROUP = GROUPS.audio;
/** May open the screen: `/dev/fb0` and `/dev/dri/card0`. */
export const VIDEO_GROUP = GROUPS.video;

/**
 * The groups that `login` gives the ordinary account for a program with a
 * screen or sound. A test that starts one with `spawn` has to say them.
 */
export const DEVICE_GROUPS: number[] = Object.values(GROUPS);
