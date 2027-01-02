/* kandelodraw font engine — stb_truetype over a bundled monospace face.
 *
 * The default font (Inconsolata Regular) is embedded in the archive as a
 * byte array, so kandelo_font_load_default() needs no file at runtime and no
 * font staged into the VFS. Text is UTF-8: every codepoint up to U+10FFFF
 * decodes (one the face lacks draws its .notdef glyph), and malformed,
 * truncated, overlong or surrogate sequences decode to U+FFFD. Decoding
 * never reads past the terminating NUL.
 */
#ifndef KANDELODRAW_FONT_H
#define KANDELODRAW_FONT_H

#include "kandelodraw.h"

/* Opaque font handle: an stb_truetype face + a fixed-size glyph cache. */
struct kandelo_font;

/* Load the bundled font at `px_size` LOGICAL pixels. Glyphs are rasterized
 * at px_size * kandelo_scale(), captured at load time, so load fonts only after
 * the scale is set. Valid px_size is [4, 256];
 * out of range returns NULL with errno = EINVAL. Returns NULL / ENOMEM on
 * allocation failure. */
struct kandelo_font *kandelo_font_load_default(int px_size);

void kandelo_font_destroy(struct kandelo_font *f);

/* Logical width of a UTF-8 string in this font (for layout before
 * kandelo_text). */
int kandelo_text_width(struct kandelo_font *f, const char *utf8);

/* Render a UTF-8 string with (x, y) as the logical BASELINE (not the
 * top-left), alpha-blended into the surface. */
void kandelo_text(struct kandelo_surface *s, struct kandelo_font *f,
              int x, int y, const char *utf8, kandelo_color color);

/* Font metrics in LOGICAL pixels at the loaded size. height = ascent +
 * descent; ascent = baseline above the origin. Used for row/label layout. */
int kandelo_font_height_px(struct kandelo_font *f);
int kandelo_font_ascent_px(struct kandelo_font *f);

#endif /* KANDELODRAW_FONT_H */
