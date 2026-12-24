# Simon Tatham's Portable Puzzle Collection

Forty single-player logic games. They need a display: choose one from the
Games menu of the LXDE desktop, or type its name in a terminal there.

| To play | Command |
|---|---|
| Mines | `sgt-mines` |
| Solo (Sudoku) | `sgt-solo` |
| Any other game | `sgt-` and its name in lower case |

Upstream builds one program per game for Unix. Kandelo links GTK into each
program, so forty of them would hold forty copies of it. The patch gives the
Unix build the single program that upstream already makes for Windows and
macOS. Each command is a link to it, and it starts the game it was called as.

## No manual

Upstream has no pages for `man`. Its manual is a Halibut document that becomes
HTML on Unix, and Halibut is not among the build tools. The two manual entries
in a game's Help menu therefore open nothing. The manual is on the
[upstream site](https://www.chiark.greenend.org.uk/~sgtatham/puzzles/doc/).
