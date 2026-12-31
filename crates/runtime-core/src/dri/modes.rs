//! Modes supported by the virtual monitor. Its scanout has no fixed panel
//! timing: the host fits whichever framebuffer the guest selects.
//!
//! The preferred mode is derived here from the display the host reports
//! (`computer_request_wire::KIND_REPORT_DISPLAY`): the host states the size of the pane it
//! shows the display in and the image's declared maximum, and Rust decides
//! which mode the connector advertises (`preferred_mode_size`).

use alloc::vec::Vec;
use wasm_posix_shared::dri::KandeloDrmModeModeinfo;

/// The smallest mode the virtual connector advertises.
pub const MIN_MODE: (u32, u32) = (640, 480);
/// The largest mode the virtual connector advertises, and the largest an
/// EDID detailed timing in `edid::build` describes.
pub const MAX_MODE: (u32, u32) = (3840, 2160);
/// The preferred mode before the host has reported a display (Node hosts,
/// headless CRTCs).
pub const DEFAULT_MODE: (u32, u32) = (1920, 1080);
/// A reported size is in 1/256 pixel, so a reference grid such as
/// 800x567 CSS pixels at a 1.5 image scale (533.33x378) rounds once, here.
pub const REPORT_SUBPIXELS: u32 = 256;
/// The CSS reference density: a display reported as a reference grid has
/// no physical size of its own, so the connector reports the mode at it.
pub const REFERENCE_PIXELS_PER_INCH: u32 = 96;

/// What the owner of the computer last reported about the display
/// (`computer_request_wire::KIND_REPORT_DISPLAY`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayReport {
    /// The pane's size in 1/256 pixel: device pixels for a native display,
    /// or the reference grid (CSS pixels over the image's scale).
    pub width: u32,
    pub height: u32,
    /// The image's declared maximum mode (`presentation.displayMaxSize`),
    /// if it declares one.
    pub maximum: Option<(u32, u32)>,
    /// The display's physical size in millimetres, `(0, 0)` when unknown.
    pub mm: (u32, u32),
    /// The size is a reference grid, which has no physical size of its
    /// own: the connector reports the mode at the reference density.
    pub reference: bool,
}

/// The most pixels on one side of what is drawn: an absurd report must not
/// make the host allocate an absurd picture.
const MAX_DRAWN: u32 = 4096;

/// The size at which the host draws the display: its own pixels, or the mode
/// for a reference grid.
pub fn drawn_size(report: &DisplayReport) -> (u32, u32) {
    if report.reference {
        return preferred_mode_size(Some(report));
    }
    let pixels = |size: u32| {
        round_div(size.into(), REPORT_SUBPIXELS.into()).clamp(1, MAX_DRAWN.into()) as u32
    };
    (pixels(report.width), pixels(report.height))
}

fn round_div(numerator: u64, denominator: u64) -> u64 {
    (2 * numerator + denominator) / (2 * denominator)
}

/// The preferred mode for a reported display, even-aligned.
///
/// 1. A pane below the 640x480 minimum is scaled up as a whole until both
///    axes meet it, so the mode keeps the pane's aspect and fills it.
/// 2. A pane above the maximum (the image's declared maximum, else
///    3840x2160) is scaled down as a whole until it fits, keeping its
///    aspect. The image's maximum bounds real guest framebuffers, so no
///    step may exceed it.
/// 3. A pane whose aspect the range [minimum, maximum] cannot hold at any
///    scale is still fitted down as a whole when an axis is over its
///    maximum (step 2), and then each axis is clamped into the range on
///    its own. The maximum wins on every axis. 1000x1500 under 1280x720
///    fits to 480x720 and clamps to 640x720, filling 75% of the pane
///    where clamping alone (1000x720) filled 48%.
/// 4. The bound on such a degenerate aspect: it is never scaled up, so no
///    axis grows beyond the larger of its own size and the minimum.
///    WHY: such a mode is letterboxed in the pane whatever its size, so
///    scaling up only enlarges the axis that already met its minimum.
///    A 20x600 strip reported during a layout transition became 640x2160,
///    nearly the largest mode, and clients keep the mode they read at
///    startup. Clamped per axis it is 640x600.
pub fn preferred_mode_size(report: Option<&DisplayReport>) -> (u32, u32) {
    let Some(report) = report.filter(|r| r.width != 0 && r.height != 0) else {
        return DEFAULT_MODE;
    };
    let (min_w, min_h) = MIN_MODE;
    let (max_w, max_h) = report.maximum.map_or(MAX_MODE, |(w, h)| {
        (w.clamp(MIN_MODE.0, MAX_MODE.0) & !1, h.clamp(MIN_MODE.1, MAX_MODE.1) & !1)
    });
    let s = u64::from(REPORT_SUBPIXELS);
    let (w, h) = (u64::from(report.width), u64::from(report.height));
    let (min_w64, min_h64, max_w64, max_h64) =
        (u64::from(min_w), u64::from(min_h), u64::from(max_w), u64::from(max_h));
    // Some uniform scale puts both axes in range exactly when the minimum's
    // scale for one axis is no larger than the maximum's for the other.
    let holdable = min_w64 * h <= max_h64 * w && min_h64 * w <= max_w64 * h;
    let over_maximum = w > max_w64 * s || h > max_h64 * s;
    // Step 2: the axis that needs the smaller factor binds.
    let fit_down = || {
        if max_w64 * h <= max_h64 * w {
            (max_w64, round_div(h * max_w64, w))
        } else {
            (round_div(w * max_h64, h), max_h64)
        }
    };
    let (width, height) = if holdable && (w < min_w64 * s || h < min_h64 * s) {
        // Step 1: the axis that needs the larger factor binds.
        if min_w64 * h >= min_h64 * w {
            (min_w64, round_div(h * min_w64, w))
        } else {
            (round_div(w * min_h64, h), min_h64)
        }
    } else if over_maximum {
        // Steps 2 and 3: holdable or not, a pane over the maximum fits down.
        fit_down()
    } else {
        (round_div(w, s), round_div(h, s))
    };
    let clamp = |value: u64, low: u32, high: u32| -> u32 {
        (u32::try_from(value).unwrap_or(u32::MAX) & !1).clamp(low, high)
    };
    (clamp(width, min_w, max_w), clamp(height, min_h, max_h))
}

/// The connector's physical size for a report: the host's, or the mode at
/// the reference density when the report is a reference grid, or `(0, 0)`
/// (unknown) before any report.
pub fn connector_mm(report: Option<&DisplayReport>) -> (u32, u32) {
    match report {
        None => (0, 0),
        Some(r) if r.reference => {
            let (w, h) = preferred_mode_size(report);
            let mm = |px: u32| (u64::from(px) * 254 + 5 * u64::from(REFERENCE_PIXELS_PER_INCH))
                / (10 * u64::from(REFERENCE_PIXELS_PER_INCH));
            (mm(w) as u32, mm(h) as u32)
        }
        Some(r) => r.mm,
    }
}

/// A synthetic 60 Hz mode of `width` x `height` with `mode_type`.
fn synthetic_mode(width: u16, height: u16, mode_type: u32) -> KandeloDrmModeModeinfo {
    let htotal = width + 280;
    let vtotal = height + 45;
    let mut mode = KandeloDrmModeModeinfo {
        clock: (u32::from(htotal) * u32::from(vtotal) * 60 + 500) / 1000,
        hdisplay: width,
        hsync_start: width + 88,
        hsync_end: width + 132,
        htotal,
        vdisplay: height,
        vsync_start: height + 4,
        vsync_end: height + 9,
        vtotal,
        vrefresh: 60,
        mode_type,
        ..Default::default()
    };
    let name = alloc::format!("{width}x{height}");
    mode.name[..name.len()].copy_from_slice(name.as_bytes());
    mode
}

/// The connector's preferred mode for a report: PREFERRED | DRIVER.
pub fn preferred_mode(report: Option<&DisplayReport>) -> KandeloDrmModeModeinfo {
    let (width, height) = preferred_mode_size(report);
    // Both fit u16: the range ends at 3840x2160.
    synthetic_mode(width as u16, height as u16, (1 << 3) | (1 << 6))
}

/// Keep the host's density-aware preferred mode first, followed by standard
/// modes. Publishing alternatives must not change a compositor's default.
pub fn connector_modes(preferred: KandeloDrmModeModeinfo) -> Vec<KandeloDrmModeModeinfo> {
    let mut modes = Vec::new();
    if preferred.hdisplay != 0 && preferred.vdisplay != 0 {
        modes.push(preferred);
    }
    for (width, height) in [
        (640, 480),
        (800, 600),
        (960, 540),
        (1024, 768),
        (1280, 720),
        (1280, 800),
        (1280, 960),
        (1280, 1024),
        (1366, 768),
        (1440, 900),
        (1600, 900),
        (1600, 1200),
        (1680, 1050),
        (1920, 1080),
        (1920, 1200),
        (2560, 1440),
        (3840, 2160),
    ] {
        if modes
            .iter()
            .any(|m| m.hdisplay == width && m.vdisplay == height)
        {
            continue;
        }
        // Synthetic 60 Hz timings, matching the preferred mode's. DRIVER
        // only: alternatives must never become preferred.
        modes.push(synthetic_mode(width, height, 1 << 6));
    }
    modes
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u32 = REPORT_SUBPIXELS;

    fn size(width: u32, height: u32, maximum: Option<(u32, u32)>) -> (u32, u32) {
        preferred_mode_size(Some(&DisplayReport { width: width * S, height: height * S, maximum, ..Default::default() }))
    }

    #[test]
    fn no_report_or_hidden_pane_is_the_default_mode() {
        assert_eq!(preferred_mode_size(None), DEFAULT_MODE);
        assert_eq!(size(0, 0, None), DEFAULT_MODE);
        assert_eq!(size(800, 0, None), DEFAULT_MODE);
    }

    #[test]
    fn a_pane_in_range_is_its_own_size_even_aligned() {
        assert_eq!(size(2412, 1080, None), (2412, 1080));
        assert_eq!(size(1471, 1081, None), (1470, 1080));
        assert_eq!(size(1280, 720, Some((1280, 720))), (1280, 720));
    }

    #[test]
    fn a_small_pane_scales_up_uniformly_to_the_minimum() {
        assert_eq!(size(320, 200, None), (768, 480));
        // 800x567 CSS at a 1.5 image scale: the grid is fractional and
        // rounds once, in the derivation.
        let grid = DisplayReport { width: 800 * S * 2 / 3, height: 567 * S * 2 / 3, ..Default::default() };
        assert_eq!(preferred_mode_size(Some(&grid)), (676, 480));
        // A portrait phone pane keeps its aspect too.
        assert_eq!(size(390, 700, None), (640, 1148));
    }

    #[test]
    fn a_large_pane_fits_the_maximum_keeping_its_aspect() {
        assert_eq!(size(10000, 5000, None), (3840, 1920));
        assert_eq!(size(1920, 1080, Some((1280, 720))), (1280, 720));
        assert_eq!(size(1000, 1000, Some((1280, 720))), (720, 720));
    }

    #[test]
    fn the_image_maximum_wins_over_the_minimum_scale_up() {
        // Review I1: scaling 400x1000 up to the minimum (640x1600) and
        // then fitting 1280x720 (288x720) cannot hold both, so the axes
        // are clamped and the maximum wins: never 640x1600.
        assert_eq!(size(400, 1000, Some((1280, 720))), (640, 720));
        // An odd declared maximum is still an even, in-bound mode.
        assert_eq!(size(2000, 1000, Some((1281, 721))), (1280, 640));
    }

    #[test]
    fn the_session_reports_derive_the_modes_the_session_once_derived() {
        // The cases the session's tests held while it derived the mode in
        // TypeScript (kandelo-session.test.ts), as reference grids.
        let grid = |w: f64, h: f64, maximum| preferred_mode_size(Some(&DisplayReport {
            width: (w * f64::from(S)).round() as u32,
            height: (h * f64::from(S)).round() as u32,
            maximum,
            reference: true,
            ..Default::default()
        }));
        assert_eq!(grid(500.0 / 1.5, 320.0 / 1.5, None), (750, 480));
        assert_eq!(grid(1439.0 / 1.5, 809.0 / 1.5, None), (958, 538));
        assert_eq!(grid(1440.0 / 1.5, 810.0 / 1.5, None), (960, 540));
        assert_eq!(grid(720.0, 405.0, None), (852, 480));
        let max = Some((1280, 720));
        assert_eq!(grid(3840.0, 2160.0, max), (1280, 720));
        assert_eq!(grid(3840.0, 2052.0, max), (1280, 684));
        assert_eq!(grid(2560.0, 1332.0, max), (1280, 666));
        assert_eq!(grid(800.0, 600.0, max), (800, 600));
        assert_eq!(grid(480.0, 320.0, max), (720, 480));
    }

    #[test]
    fn a_degenerate_aspect_is_clamped_per_axis_without_scaling() {
        // Review I1: a transient 20x600 strip was 640x2160.
        assert_eq!(size(20, 600, None), (640, 600));
        assert_eq!(size(2000, 100, None), (2000, 480));
        assert_eq!(size(100_000, 10, None), (3840, 480));
    }

    #[test]
    fn a_degenerate_aspect_over_the_maximum_fits_down_before_clamping() {
        // Review 9b M2: the ruled order, fitting within the maximum first.
        assert_eq!(size(1000, 1500, Some((1280, 720))), (640, 720));
        assert_eq!(size(1000, 4000, None), (640, 2160));
        // Wide: 4000x500 under 1280x720 fits to 1280x160, then 1280x480.
        assert_eq!(size(4000, 500, Some((1280, 720))), (1280, 480));
    }

    #[test]
    fn every_mode_is_even_and_in_range_and_holdable_aspects_are_kept() {
        let maxima = [None, Some((1280, 720)), Some((640, 480)), Some((3840, 2160)), Some((1000, 2000))];
        for maximum in maxima {
            let (max_w, max_h) = maximum.map_or(MAX_MODE, |(w, h)| (w & !1, h & !1));
            for w in (1..5000).step_by(37) {
                for h in (1..5000).step_by(41) {
                    let (mw, mh) = size(w, h, maximum);
                    assert!(mw % 2 == 0 && mh % 2 == 0, "{w}x{h} {maximum:?} -> {mw}x{mh}");
                    assert!((640..=max_w).contains(&mw) && (480..=max_h).contains(&mh),
                        "{w}x{h} {maximum:?} -> {mw}x{mh}");
                    let holdable = 640 * h <= max_h * w && 480 * w <= max_w * h;
                    if holdable {
                        // Within even-alignment and rounding of the pane's aspect.
                        let error = (f64::from(mw) / f64::from(mh)) / (f64::from(w) / f64::from(h));
                        let slack = 3.0 / f64::from(mw.min(mh));
                        assert!((error - 1.0).abs() <= slack, "{w}x{h} {maximum:?} -> {mw}x{mh}");
                    } else {
                        // The degenerate bound: no axis beyond its own size
                        // or the minimum.
                        assert!(mw <= w.max(640) + 1 && mh <= h.max(480) + 1, "{w}x{h} {maximum:?} -> {mw}x{mh}");
                        // Over the maximum, it was fitted down first: no
                        // axis exceeds its fitted size or the minimum.
                        if w > max_w || h > max_h {
                            let factor = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
                            let fitted = |v: u32| (f64::from(v) * factor).round() as u32 + 1;
                            assert!(mw <= fitted(w).max(640) && mh <= fitted(h).max(480), "{w}x{h} {maximum:?} -> {mw}x{mh}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reference_grid_reports_the_mode_at_96_pixels_per_inch() {
        let grid = DisplayReport { width: 1280 * S, height: 720 * S, reference: true, ..Default::default() };
        assert_eq!(connector_mm(Some(&grid)), (339, 191));
        let native = DisplayReport { width: 2880 * S, height: 1620 * S, mm: (381, 214), ..Default::default() };
        assert_eq!(connector_mm(Some(&native)), (381, 214));
        assert_eq!(connector_mm(None), (0, 0));
    }

    #[test]
    fn preferred_mode_is_preferred_and_driver_with_60_hz_timings() {
        let mode = preferred_mode(Some(&DisplayReport { width: 1206 * S, height: 540 * S, ..Default::default() }));
        assert_eq!((mode.hdisplay, mode.vdisplay, mode.vrefresh), (1206, 540, 60));
        assert_eq!(mode.mode_type, (1 << 3) | (1 << 6));
        assert_eq!(&mode.name[..8], b"1206x540");
        assert_eq!(preferred_mode(None).hdisplay, 1920);
    }

    #[test]
    fn preserves_preferred_mode_and_removes_duplicate_standard_size() {
        for (width, height) in [(960, 540), (1920, 1080), (1470, 1080)] {
            let modes = connector_modes(KandeloDrmModeModeinfo {
                hdisplay: width,
                vdisplay: height,
                mode_type: (1 << 3) | (1 << 6),
                ..Default::default()
            });
            assert_eq!((modes[0].hdisplay, modes[0].vdisplay), (width, height));
            assert_eq!(
                modes.iter().filter(|m| m.mode_type & (1 << 3) != 0).count(),
                1
            );
            assert_eq!(
                modes
                    .iter()
                    .filter(|m| m.hdisplay == width && m.vdisplay == height)
                    .count(),
                1
            );
            assert!(
                modes
                    .iter()
                    .any(|m| m.hdisplay == 3840 && m.vdisplay == 2160)
            );
            for mode in &modes[1..] {
                let hz = u64::from(mode.clock) * 1000
                    / (u64::from(mode.htotal) * u64::from(mode.vtotal));
                assert!((59..=60).contains(&hz));
            }
        }
    }
}
