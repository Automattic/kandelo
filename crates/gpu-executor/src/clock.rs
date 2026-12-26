//! When the display has a vblank.
//!
//! Every mode the virtual connector advertises refreshes at 60 Hz, so the
//! kernel must see about 60 vblanks a second while a CRTC scans out. Where the
//! shell has a display (a browser worker whose animation frames follow it), each
//! vblank is placed on a display frame and carries that frame's timestamp, so a
//! page flip completes when the browser can actually show its framebuffer and
//! clients see display-aligned times. Where it has none (Node; WebKit, whose
//! worker frames come from a timer), or when the display stops producing frames
//! (a hidden page: browsers stop or throttle animation frames there), a timer
//! keeps the mode's rate. The shell owns the frame requests and the timer; every
//! decision is here.
//!
//! WHY frames rather than a free-running 60 Hz timer: Chromium runs a
//! `setInterval(1000 / 60)` every 16 ms against a 60 Hz display, at a phase
//! unrelated to the display's, so about one display frame in 24 received two
//! vblanks, and under load composed frames were replaced before they were
//! ever shown. Firefox ran the same timer at 58-59 Hz on the labwc desktop
//! (about 52 Hz in an idle worker).
//!
//! Display frames are decimated to the mode: a frame becomes a vblank once
//! the cumulative 60 Hz schedule says one is due (within `EARLY_MS`), never
//! sooner than `MIN_GAP_MS` after the previous vblank. A 60 Hz display
//! therefore gives a vblank on every frame, a 120 Hz display on every other
//! frame, and any faster display a mix of frame spacings averaging 60 Hz
//! (except 100-120 Hz panels whose frames are closer than `MIN_GAP_MS`,
//! which give every other frame: 110 Hz gives 55). A display slightly faster
//! than 60 Hz skips a frame now and then (60.05 Hz skips one in about 1200)
//! so the vblank rate stays the mode's: every vblank the mode does not
//! account for would be one a client could not have predicted.
//! A display slower than 60 Hz (or a browser throttling frames, as
//! low-power modes do) gives one vblank per frame it shows: a frame the
//! browser cannot show is not a vblank. When no frame arrives for
//! `ABSENT_MS`, the timer takes over at the mode's rate until frames resume.
//!
//! WHY a hidden page keeps 60 Hz rather than stopping or slowing: the CRTC
//! the guest turned on is still on. Turning a display off is the guest's
//! decision (DPMS, `ACTIVE`), which stops the vblank counter in the kernel;
//! a page the user is not looking at is a monitor nobody watches, which on
//! Linux keeps scanning out at its mode's refresh. Slowing vblanks while
//! hidden would make vblank counts disagree with the advertised mode, and
//! stopping them would stall every client waiting for a flip.

/// The refresh every advertised connector mode declares.
pub const PERIOD_MS: f64 = 1000.0 / 60.0;
/// A frame this much before the due time still takes the vblank. Less than
/// half a 120 Hz frame, so a 120 Hz display never ticks on both frames.
pub const EARLY_MS: f64 = PERIOD_MS * 0.4;
/// The closest two frame vblanks can be.
pub const MIN_GAP_MS: f64 = PERIOD_MS * 0.6;
/// No display frame for this long means the display stopped (a hidden page)
/// and the timer keeps the mode's rate. Longer than a 30 Hz frame, so a
/// throttled display is still followed frame by frame.
pub const ABSENT_MS: f64 = PERIOD_MS * 2.5;

/// All times are milliseconds on the clock that frame timestamps use.
#[derive(Debug)]
pub struct VblankClock {
    running: bool,
    /// Display frames produced the last vblank, or are expected to.
    follows_frames: bool,
    /// The ideal time of the next vblank.
    due: f64,
    last_vblank: f64,
    timer_at: f64,
}

impl VblankClock {
    pub const fn new() -> Self {
        Self { running: false, follows_frames: false, due: 0.0, last_vblank: f64::NEG_INFINITY, timer_at: 0.0 }
    }

    /// Run while vblanks are `wanted`. `frames`: the shell can request display
    /// frames. Returns when its timer must fire, or `None` when stopped. While it
    /// runs, the shell also keeps one frame requested if it can.
    pub fn sync(&mut self, wanted: bool, frames: bool, now: f64) -> Option<f64> {
        if wanted && !self.running {
            self.follows_frames = frames;
            self.due = now + PERIOD_MS;
            self.last_vblank = f64::NEG_INFINITY;
            self.timer_at = now + if frames { ABSENT_MS } else { PERIOD_MS };
        } else if self.follows_frames && !frames {
            // The shell found that it cannot animate after all.
            self.follows_frames = false;
            self.timer_at = self.due;
        }
        self.running = wanted;
        wanted.then_some(self.timer_at)
    }

    /// The display showed a frame with timestamp `time`. Whether it is a vblank.
    pub fn frame(&mut self, time: f64) -> bool {
        if !self.running {
            return false;
        }
        // Frames are flowing: the timer only watches for their absence.
        self.follows_frames = true;
        self.timer_at = time + ABSENT_MS;
        if time < self.due - EARLY_MS || time < self.last_vblank + MIN_GAP_MS {
            return false;
        }
        self.last_vblank = time;
        // Keep the schedule cumulative, so frames arriving faster than the mode
        // average the mode's rate (a frame before the early window is skipped),
        // but never more than EARLY_MS behind this frame, so frames arriving
        // slower than the mode leave no debt that later fast frames would repay
        // with extra vblanks. MIN_GAP_MS still bounds how close two can be.
        self.due = (self.due + PERIOD_MS).max(time + PERIOD_MS - EARLY_MS);
        true
    }

    /// The timer fired at `now`: a vblank, unless the clock was stopped.
    pub fn timer(&mut self, now: f64) -> bool {
        if !self.running {
            return false;
        }
        self.last_vblank = now;
        // Cumulative while on time, so the average rate is the mode's even when
        // timers fire late; a timer more than half a period late (a busy worker,
        // or the first tick after frames stopped) restarts the schedule rather
        // than bursting to catch up.
        self.due = if now - self.due <= PERIOD_MS / 2.0 { self.due } else { now } + PERIOD_MS;
        self.timer_at = self.due;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the clock against a display with a frame every `frame` ms (none if
    /// `None`) for `ms`, and return the vblank times.
    fn run(clock: &mut VblankClock, from: f64, ms: f64, frame: Option<f64>, late: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut next_frame = frame.map(|f| from + f);
        while let Some(timer) = clock.sync(true, true, from) {
            let timer = timer + late;
            let at = next_frame.map_or(timer, |f| f.min(timer));
            if at > from + ms {
                break;
            }
            let vblank = if next_frame == Some(at) {
                next_frame = Some(at + frame.unwrap());
                clock.frame(at)
            } else {
                clock.timer(at)
            };
            if vblank {
                out.push(at);
            }
        }
        out
    }

    fn rate(vblanks: &[f64]) -> f64 {
        (vblanks.len() - 1) as f64 * 1000.0 / (vblanks.last().unwrap() - vblanks[0])
    }

    #[test]
    fn a_timer_keeps_the_rate_without_a_display() {
        let mut clock = VblankClock::new();
        let mut now = 1000.0;
        let mut vblanks = Vec::new();
        while vblanks.len() < 600 {
            // Every timer is 3 ms late.
            now = clock.sync(true, false, now).unwrap().max(now) + 3.0;
            assert!(clock.timer(now));
            vblanks.push(now);
        }
        assert!((rate(&vblanks) - 60.0).abs() < 0.1, "{}", rate(&vblanks));
        // A stall is not caught up on.
        now += 500.0;
        assert!(clock.timer(now));
        assert_eq!(clock.sync(true, false, now), Some(now + PERIOD_MS));
    }

    #[test]
    fn vblanks_follow_the_displays_frames() {
        for (hz, expected) in [
            (60.0, 60.0), (59.9, 59.9), (60.05, 60.0), (120.0, 60.0), (144.0, 60.0), (165.0, 60.0), (240.0, 60.0),
            // No two vblanks come closer than 0.6 periods.
            (110.0, 55.0),
            // One for each frame it shows.
            (50.0, 50.0), (30.0, 30.0),
        ] {
            let vblanks = run(&mut VblankClock::new(), 500.0, 20_000.0, Some(1000.0 / hz), 0.0);
            assert!((rate(&vblanks) - expected).abs() < 0.6, "{hz} Hz gave {}", rate(&vblanks));
            assert!(vblanks.windows(2).all(|pair| pair[1] - pair[0] >= MIN_GAP_MS), "{hz} Hz");
        }
    }

    #[test]
    fn a_hidden_page_keeps_the_rate_until_frames_resume() {
        let mut clock = VblankClock::new();
        let shown = run(&mut clock, 0.0, 1000.0, Some(PERIOD_MS), 0.0);
        let hidden = run(&mut clock, 1000.0, 1000.0, None, 0.0);
        assert!(hidden[0] - shown.last().unwrap() <= ABSENT_MS + 0.001);
        assert!((rate(&hidden) - 60.0).abs() < 0.1);
        let again = run(&mut clock, 2000.0, 1000.0, Some(PERIOD_MS), 0.0);
        assert!((58..=61).contains(&again.len()), "{}", again.len());
        assert!(again[0] - hidden.last().unwrap() >= MIN_GAP_MS);
        // One more timer vblank may come before the first frame.
        assert!(again[1..].windows(2).all(|pair| (pair[1] - pair[0] - PERIOD_MS).abs() < 1e-6), "one on each frame");
    }

    #[test]
    fn late_frame_callbacks_give_one_vblank_each() {
        // Two callbacks in a row after a stall, with their own timestamps.
        let mut clock = VblankClock::new();
        clock.sync(true, true, 0.0);
        assert!(clock.frame(PERIOD_MS));
        assert!(clock.frame(3.0 * PERIOD_MS));
        assert!(!clock.frame(3.0 * PERIOD_MS), "one display frame is one vblank");
        assert!(clock.frame(4.0 * PERIOD_MS));
    }

    #[test]
    fn a_shell_that_cannot_animate_falls_back_to_the_timer() {
        let mut clock = VblankClock::new();
        assert_eq!(clock.sync(true, true, 0.0), Some(ABSENT_MS));
        assert_eq!(clock.sync(true, false, 1.0), Some(PERIOD_MS));
    }

    #[test]
    fn a_stopped_clock_gives_nothing_and_starts_afresh() {
        let mut clock = VblankClock::new();
        assert_eq!(clock.sync(false, true, 0.0), None);
        clock.sync(true, true, 0.0);
        assert!(clock.frame(PERIOD_MS));
        assert_eq!(clock.sync(false, true, 20.0), None);
        assert!(!clock.frame(2.0 * PERIOD_MS) && !clock.timer(40.0));
        assert_eq!(clock.sync(true, true, 1000.0), Some(1000.0 + ABSENT_MS));
        assert!(!clock.frame(1001.0), "a full period first");
    }

    #[test]
    fn while_frames_flow_the_timer_never_fires() {
        let mut clock = VblankClock::new();
        for i in 1..100 {
            let at = f64::from(i) * PERIOD_MS;
            assert!(clock.sync(true, true, at - PERIOD_MS).unwrap() > at);
            clock.frame(at);
        }
    }
}
