# WEBKIT-GRID-ITEM-ABSPOS-INSERT-SHRINK

Status: confirmed.

## Defect

Take a grid container with a definite height and an explicit column
template (`grid-template-columns: minmax(0, 1fr)`), holding one grid item
that is a flex container and a containing block (`display: flex;
position: relative`). The item's row is `auto` (or `minmax(0, 1fr)`), so
it fills the grid's height, and the item stretches to fill the row. When an
absolutely positioned child is added to the item, WebKit lays the item out
again at its content height. The row and the grid keep their full height;
only the item shrinks, and it stays shrunk until another change lays it
out.

The row fills the grid (CSS Grid Layout 1 §12.8, "Stretch auto Tracks"),
the item stretches to the row (§6.2, "Grid Item Sizing": `normal` behaves
as `stretch`), and an absolutely positioned child of a flex container
takes no part in its layout (CSS Flexbox 1 §4.1). Adding the child must not
change the item's height.

## Why Kandelo is affected

The computer view (`apps/browser-demos/pages/kandelo/views/ComputerView.tsx`)
places its primary surface, `.kcomputer-view-primary` (`display: flex;
position: relative`), in `.kcomputer-view-workspace`. A KMS pane mounted while a
computer boots is measured while hidden: its slot is absolutely positioned
over the visible one (`.kcomputer-view-primary-slot.is-hidden.is-measured`), so
the pane reports its size to the kernel before the computer's command picks
a video mode.

While the workspace was a one-cell grid, adding that slot made WebKit
shrink `.kcomputer-view-primary` from the workspace's 786 px to 580.8 px (the
visible slot's content) in a 1280 x 900 page. The KMS pane's
ResizeObserver reported the smaller size, and the kernel was first given a
display size the pane never shows. `kandelo-kms-viewport.spec.ts` checks
that every viewport size observed during a Freeciv launch is the same and
failed on WebKit at both densities.

## Workaround and its cost

`.kcomputer-view-workspace` is a flex column rather than a one-cell grid
(`apps/browser-demos/pages/kandelo/styles.css`, tagged). The grid had
held one column and one row since the demo guide column was removed, so
nothing is given up.

## Evidence

- Kandelo, Playwright WebKit 27.2 (`webkit-2405`), macOS: a diagnostic
  observed `.kcomputer-view-workspace`, `.kcomputer-view-primary` and the KMS viewport
  from the workspace's first layout. Both started at 1280 x 786. When the
  KMS slot was inserted, `.kcomputer-view-primary` became 1280 x 580.8 with the
  workspace still 1280 x 786. Firefox 162 kept 786 throughout. Giving the
  grid an explicit `grid-template-rows: minmax(0, 1fr)` did not change the
  WebKit result. With the workspace as a flex column, `.kcomputer-view-primary`
  stayed 786 when the slot was inserted, and the spec passed on WebKit at
  both densities.
- `repro/repro.html`, 2026-12-19, macOS: reproduced on Playwright WebKit
  27.2 (`webkit-2405`, Playwright 1.66, and `webkit-2388`, Playwright
  1.65.2): item 600 px before, 200 px after, grid 600 px. Not reproduced on
  the controls Chromium 160.0.8195.19, Chromium 159.0.8154.6, Firefox 162.0
  and Firefox 159.0.
- Reduction, WebKit 27.2: the item shrinks with an `auto` or
  `minmax(0, 1fr)` row and a `min-height: 0` item. It keeps its height when
  the grid has no column template, when the item is a block container, when
  the item has `height: 100%`, and when the added child is in flow.
- Native Safari has not been checked.

## Why this is not a Kandelo defect

The reproduction is a static page with no Kandelo code: one grid, one flex
item, one absolutely positioned child added after two animation frames. It
checks first that the item fills the row before the child is added (else
`inconclusive`), then that it still does after.

## Draft upstream report

Not filed.

**Title:** Flex grid item shrinks to content height after an absolutely
positioned child is appended

**Component:** Layout and Rendering (CSS Grid)

**Summary:** In a definite-height grid with `grid-template-columns:
minmax(0, 1fr)`, a stretched grid item with `display: flex; position:
relative` shrinks to its content height when an absolutely positioned
child is appended to it. The grid and its row keep their height.

**Steps:** open `repro.html` (attached).

**Expected:** the item stays 600 px tall, the height of its stretched row,
as in Chromium and Firefox.

**Actual:** the item becomes 200 px tall, its in-flow content's height;
the grid stays 600 px.

**Versions:** Playwright WebKit 27.2 (`webkit-2388`, `webkit-2405`) on
macOS.

## Removal criteria

Nothing has to be reverted: the flex workspace is the simpler layout and
can stay. When released Safari versions Kandelo supports no longer
reproduce, remove the tag and the constraint it states, and retire this
entry. Until then, do not make `.kcomputer-view-workspace` a grid with a column
template again.
