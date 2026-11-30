# SDL2 on Kandelo

SDL2 programs use OSS playback through `/dev/dsp`. Closing an SDL audio
device allows a running sink to empty its queued samples for the
negotiated buffer duration. If the browser's audio clock stays suspended,
the SDL port cancels the unplayed tail so the application can exit.

The playback loop preserves short writes and waits for space while the
device is open. [SDL2 OSS shutdown patch](patches/0013-interrupt-oss-playback-at-shutdown.patch)
