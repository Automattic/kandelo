/*
 * wlclock — an animated analog clock, the "always alive" window of the
 * Wayland desktop demo. A libkwl toplevel that redraws its face ~10×/s
 * (self-paced through kwl_dispatch timeouts, throttled below the
 * compositor's frame-callback rate so an idle desktop is not recomposited
 * at full vblank speed).
 *
 * What it demonstrates: continuous wl_shm commits + wl_surface.frame
 * pacing from a second concurrent client while other windows get input —
 * i.e. the compositor really multiplexes clients.
 *
 * Under a tiling compositor the window is resized to fill its slot; the face
 * geometry is derived from the live surface size, so the clock scales.
 *
 * Markers on stdout for the smoke gates:
 *   WLCLOCK_READY       — window mapped + first frame committed
 *   WLCLOCK_RESIZE w=.. h=.. — the compositor dictated a new size
 *   WLCLOCK_EXIT        — clean shutdown (close box)
 */
#include <stdio.h>
#include <string.h>
#include <time.h>

#include <kwl.h>
#include <kandelodraw/kandelodraw.h>
#include <kandelodraw/kandelofont.h>

#define WIN_W 340
#define WIN_H 360
#define TIME_TEXT_H 28   /* space reserved below the face for the HH:MM:SS line */

/* sin/cos avoided on purpose: a 60-entry integer table (unit = 1/1000)
 * keeps the binary free of libm and is exact at the 60 positions a clock
 * needs. sin_q[i] = round(1000 * sin(i * 6°)), one entry per minute/second
 * tick. */
static const int sin_q[60] = {
    0,    105,  208,  309,  407,  500,  588,  669,  743,  809,
    866,  914,  951,  978,  995,  1000, 995,  978,  951,  914,
    866,  809,  743,  669,  588,  500,  407,  309,  208,  105,
    0,    -105, -208, -309, -407, -500, -588, -669, -743, -809,
    -866, -914, -951, -978, -995, -1000,-995, -978, -951, -914,
    -866, -809, -743, -669, -588, -500, -407, -309, -208, -105,
};
static int qsin(int pos60) { return sin_q[((pos60 % 60) + 60) % 60]; }
static int qcos(int pos60) { return sin_q[(((pos60 + 15) % 60) + 60) % 60]; }

/* A thick line from the centre outward: one anti-aliased capsule along
 * the hand's direction. The sin table stays integer; only the final
 * endpoint is computed in float (no libm — kandelo_line_aa uses the native
 * wasm f32.sqrt). */
static void draw_hand(struct kandelo_surface *s, int cx, int cy, int pos60, int len,
                      int thick, kandelo_color color) {
    float dx = qsin(pos60) / 1000.0f, dy = -qcos(pos60) / 1000.0f;
    kandelo_line_aa(s, cx, cy, cx + dx * len, cy + dy * len, thick, color);
}

static void draw_clock(struct kandelo_surface *s, struct kandelo_font *font) {
    kandelo_clear(s, KANDELO_RGB(0x20, 0x24, 0x30));

    /* Face geometry scales with the surface: centred above the time line,
     * radius bounded by the shorter half-axis. Hand/tick offsets stay
     * proportional to the radius so the look survives any tile size. */
    int cx = s->w / 2;
    int face_h = s->h - TIME_TEXT_H;
    int cy = face_h / 2;
    int radius = (cx < cy ? cx : cy) - 16;
    if (radius < 10) radius = 10;

    for (int i = 0; i < 60; i++) {
        float dx = qsin(i) / 1000.0f, dy = -qcos(i) / 1000.0f;
        int inner = i % 5 == 0 ? radius - radius / 10 : radius - radius / 22;
        float width = i % 5 == 0 ? 3.0f : 2.0f;
        kandelo_color c = i % 5 == 0 ? KANDELO_RGB(0xc8, 0xce, 0xdc)
                                 : KANDELO_RGB(0x5a, 0x62, 0x78);
        kandelo_line_aa(s, cx + dx * inner, cy + dy * inner,
                    cx + dx * radius, cy + dy * radius, width, c);
    }

    time_t now = time(NULL);
    struct tm tm;
    localtime_r(&now, &tm);

    int hour_pos = (tm.tm_hour % 12) * 5 + tm.tm_min / 12;
    draw_hand(s, cx, cy, hour_pos, radius * 52 / 100, 6, KANDELO_RGB(0xe4, 0xe8, 0xf2));
    draw_hand(s, cx, cy, tm.tm_min, radius * 74 / 100, 4, KANDELO_RGB(0xc0, 0xc8, 0xda));
    draw_hand(s, cx, cy, tm.tm_sec, radius * 83 / 100, 2, KANDELO_RGB(0xe0, 0x6a, 0x5a));
    kandelo_disc_aa(s, cx, cy, 4.5f, KANDELO_RGB(0xe4, 0xe8, 0xf2));

    if (font) {
        char buf[32];
        snprintf(buf, sizeof(buf), "%02d:%02d:%02d", tm.tm_hour, tm.tm_min,
                 tm.tm_sec);
        int tw = kandelo_text_width(font, buf);
        kandelo_text(s, font, (s->w - tw) / 2, s->h - 22, buf,
                 KANDELO_RGB(0x9a, 0xa4, 0xbc));
    }
}

static const char help_text[] =
    "Usage: wlclock\n"
    "\n"
    "Show an analog clock in a Wayland window.\n"
    "\n"
    "wlclock opens a 340x360 xdg-shell window on the Wayland compositor and\n"
    "draws a clock face with hour, minute and second hands and the local\n"
    "time as HH:MM:SS below it, redrawing about ten times a second. The face\n"
    "scales to the size the compositor gives the window.\n"
    "\n"
    "wlclock writes WLCLOCK_READY when its first frame is shown,\n"
    "WLCLOCK_RESIZE w=WIDTH h=HEIGHT when the compositor resizes it, and\n"
    "WLCLOCK_EXIT when the window is closed, on standard output. It exits\n"
    "with status 0 when the window is closed and 1 when the window cannot be\n"
    "created. Other arguments are ignored.\n"
    "\n"
    "Options:\n"
    "      --help     display this help and exit\n"
    "      --version  output version information and exit\n";

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "--help") == 0) {
        fputs(help_text, stdout);
        return 0;
    }
    if (argc > 1 && strcmp(argv[1], "--version") == 0) {
        fputs("wlclock (Kandelo wayland-demo) 0.1.0\n", stdout);
        return 0;
    }
    struct kwl_window *win = kwl_window_create("wlclock", WIN_W, WIN_H);
    if (!win) { fprintf(stderr, "kwl_window_create failed\n"); return 1; }
    struct kandelo_font *font = kandelo_font_load_default(20);

    draw_clock(kwl_window_surface(win), font);
    kwl_window_commit(win);
    printf("WLCLOCK_READY\n");
    fflush(stdout);

    /* ~10 fps: plenty for a sweeping second hand, and it keeps an idle
     * desktop from recompositing at full flip rate. */
    struct timespec last = {0};
    clock_gettime(CLOCK_MONOTONIC, &last);
    int running = 1;
    while (running) {
        struct kwl_event ev;
        while (kwl_dispatch(win, &ev, 40)) {
            if (ev.type == KWL_CLOSE) { running = 0; break; }
            if (ev.type == KWL_RESIZE) {
                printf("WLCLOCK_RESIZE w=%d h=%d\n", ev.x, ev.y);
                fflush(stdout);
                draw_clock(kwl_window_surface(win), font);
                kwl_window_commit(win);
            }
        }
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long ms = (now.tv_sec - last.tv_sec) * 1000 +
                  (now.tv_nsec - last.tv_nsec) / 1000000;
        if (ms >= 100) {
            last = now;
            draw_clock(kwl_window_surface(win), font);
            kwl_window_commit(win);
        }
    }

    printf("WLCLOCK_EXIT\n");
    fflush(stdout);
    if (font) kandelo_font_destroy(font);
    kwl_window_destroy(win);
    return 0;
}
