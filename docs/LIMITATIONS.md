# Limits

A limitation is a deviation between tortty's behavior and what is expected of it.
The expected comes from three places, and only from them:

- **the core of what a terminal exists to do** — text in (keyboard, IME, paste)
  and text out (parser, render, copy). Without it the work does not happen; with
  less convenience around it, it does;
- **what tortty declares itself to be** — `TERM`, the protocols it accepts, what
  terminfo announces;
- **the behavior it establishes itself** — what already exists creates the
  expectation of what that means (a split, an image, a selection).

What it does not offer yet is not a limitation, even when it is a good idea and
even when every other terminal has it. Absence counts only when the core of the
first is missing or the second declares it — never when what is missing is what
somebody would like to have. The limitation is the terminal's, not of whoever
feels it: when the population is what defines it, the entry names the population
(a missing IME matters to whoever types CJK). Everything else is an addition.

One entry, one behavior, with an id (`LIM<n>`): "does not do X" or "does X
differently from Y". The *why* comes after and does not count for the
classification.

What stays here is accepted or has no solution in sight. Planned work lives in
[`BACKLOG.md`](BACKLOG.md) (`B<n>`): the work leaves, the fact stays. Overcome, the
entry leaves here and goes to [`HISTORY.md`](HISTORY.md).

## Scope

- **LIM1 · The restored screen is a picture, not the session.** With
  `restore_state = content` what comes back is a picture — text, SGR and `OSC 8`
  links, never the process that wrote them — and it stops at the `scrollback` cap.
  The tab opens a new shell, in the directory the old one was in.
- **LIM2 · The second window is a scratch.** One tab, nothing of it remembered on the
  way out — so what the second window saw is not in the state, and closing one
  window never edits another's session. It does open at the remembered size and
  place: the geometry is the window's, the session is the owner's.
- **LIM3 · Decoration is not content.** The line that separates a restored picture
  from the new run is marked when it is written and skipped when the snapshot is
  taken: it shows on the screen and leaves no trace in the file, which is the point
  — but it also means the picture never records *where* a past run ended,
  so two runs look continuous in the restored content.
- **LIM4 · Images are stored as they arrived, not as they are drawn.** The kitty
  protocol is accepted for what `icat` needs (direct, file, temp and SHM
  transmission plus animation frames), and iTerm2's inline one
  (`OSC 1337;File=`, display only — `inline=0` would have the terminal write the
  child's bytes to disk, and that it does not do). The raw bytes are kept for the
  life of the image: a frame is a recipe composed into a texture when it is drawn,
  so an id that is never deleted costs its PNG plus its rectangles.
- **LIM5 · Composition happens at draw time.** `a=c` (a rectangle of one frame onto
  another) and `r=1` (editing the root frame, which is the image's own bytes)
  answer `EINVAL` instead of keeping a second copy of what the child already sent.
- **LIM6 · A picture bigger than the grid is cut, and a full-screen one is not
  stable.** A placement that asks for more cells than the screen has is clipped to
  the grid and its source rectangle is cut with it, so what is shown is the part
  that fits — the rest is never drawn, because the cells to draw it on do not
  exist. And the erase stays all or nothing per picture: one cell repainted by the
  child takes the picture whole. `chafa --size 200x120` on a 60x45 grid now shows a
  corner of the image (60x45 cells) and survives the prompt, but a picture that
  reaches the row the prompt is drawn on does not. Sizing to the grid, which
  `chafa` does by itself, is the way to keep a picture.

## Platform

### Linux

- **LIM7 · Without `XWayland` there is no clipboard on Wayland.** `arboard` speaks X11
  here — `wayland-data-control` is not one of its default features and the crate is
  built with `default-features = false` — so copy and paste reach the system
  through the X server, and mutter bridges that to the Wayland clipboard. With
  `DISPLAY` gone the board does not open at all: measured on 2026-11-29 in the
  GNOME guest with `DISPLAY` unset, every copy failed and every paste came back
  empty. With `XWayland` present the same measurement goes the other way: a
  `Ctrl+Shift+C` came back from `wl-paste`, and `wl-copy` went in with
  `Ctrl+Shift+V`. It is not ours to fix: for a client that owns a window the path
  is `wl_data_device`, which needs the input serial on the window's **own**
  connection, and `winit` 0.30 exposes neither the connection, the seat nor the
  serial; a helper process does not escape it either (`wl-copy` hung with no
  focus).
- **LIM8 · In a confined session the window opens and no frame presents.** There is no
  rasterizer of our own: drawing is `wgpu` and nothing else, and writing a
  cell-by-cell CPU painter is an entire renderer, not a switch. What `wgpu` offers
  **is** used — `render.rs` prefers a hardware adapter and, when there is none,
  takes the CPU one it can find (llvmpipe/lavapipe) and says so on stderr once,
  because a VM or a container without `/dev/dri` has only that. Presenting is the
  other matter: under an Xvfb of its own llvmpipe draws
  (`tools/render-check.sh` passes without `/dev/dri`), but in the owner's confined
  session on 2026-11-03 the window received no frame — Vulkan blew the present
  timeout and GL returned success without painting a pixel. Both present through
  `MIT-SHM`, which a private IPC namespace refuses, so whoever runs confined binds
  `/dev/dri` (DRI3 passes the frame by file descriptor) or shares the IPC namespace
  — measured, with the A/B in [`DEBUG.md`](DEBUG.md).

### Windows

The port is the window, the GPU and ConPTY; everything else is answered by the seam
with the reason, one line each, and the analysis is in
[`PORTABILITY.md`](PORTABILITY.md) (`B96`). What a user meets as a limit:

- **LIM9 · The child's last words are not printed.** Closing the pty is
  `ClosePseudoConsole`, and a Unix signal has no equivalent — the farewell a program
  writes on `SIGHUP` never reaches the screen.
- **LIM10 · A filename carrying a pair of `%` cannot be dropped.** At a `cmd.exe`
  prompt `%name%` is an expansion and a caret does not escape it, so a path with
  two `%` is refused with a notice instead of being typed — and under
  `setlocal enabledelayedexpansion` a pair of `!` would join it, a switch the
  terminal cannot see from the prompt. Everything else a Windows filename allows
  survives the quotes the drop carries: `&`, `|`, `<`, `>`, `^` and `(` are
  literal between them.
- **LIM11 · A console window opens with the terminal** and covers part of the grid:
  the executable is console-subsystem, so `--selftest`, `--version` and the `GPU:`
  line exist — the very output used to validate the port — and the console comes
  with them (`start /min "" tortty.exe` minimizes it). Choosing per-run instead of
  per-build is the open question in `B96`.
- **LIM12 · The tab title falls back to the program name.** There is no `/proc`, so the
  cwd of the program in front of the pty is not known.

## Emulation

The wire is `TERM=xterm-256color`: we do not invent our own terminfo entry — the
goal is that `vim`, `mc`, `less` and `dmesg` work with what already exists. The
limits below that name `IRM`, `DECKPAM` or the kitty protocol are the price of that
promise.

- **LIM13 · An emoji face without the ZWJ ligature draws only its base character.**
  The marking combines correctly and the width is right, but the picture is the
  first emoji of the cluster. The cluster lives in `Row.tail`, beside the cells, so
  the 20-byte cell does not grow; the cap there is 16 codepoints (a family of four
  is seven), and what does not fit is left out.
- **LIM14 · A cluster never crosses a row**, so a sequence broken across a wrap is two
  cells. The reflow carries the tail with its cell, so a resize and a restore
  into another width keep the picture.
- **LIM15 · Bidi reordering is not done.** A right-to-left line is not reordered, and a
  cluster that would come out of order falls back to cell by cell — whoever reads
  Hebrew or Arabic reads the line in logical order.
- **LIM16 · A run of one cell is not shaped** — no context, no ligature: it is the
  doom-fire case, 2400 runs of 1. A font that merges N cells is only used when the
  advance fits, ±10%.
- **LIM17 · The cursor and the selection break the ligature** around them, because those
  cells become runs of their own.
- **LIM18 · A block selection is a rectangle of the screen, not of the text**: a resize
  carries it by its two corners through the reflow, so a block dragged across rows
  that rewrap comes back near — not equal — to what it was. Re-deriving it would mean
  re-finding each row's text, which is the cost the shape does not pay for.
- **LIM20 · No `IRM`** (insert mode). `xterm-256color` declares `smir`/`rmir`, so a
  program that asks for insert mode gets the mode it did not ask for. It costs more
  than it looks — inserting a cell means a branch in `put_ascii_run`, which is the
  parser's hot path.
- **LIM21 · No DECDL/DECDHL** and no double-height: nothing draws them, so a program
  that asks for a double-height line gets a single-height one.

### Keyboard

- **LIM22 · No IME: whoever types CJK cannot type.** Composition is not done
  (`winit::Ime` exists on every target), so a Japanese, Chinese or Korean user has no
  way to enter text — it is not one resource less, it is the primary function missing
  in that language (`B93`).
- **LIM23 · `DECKPAM` is tracked, not honored**: `ESC =`/`ESC >` set and clear the mode
  (`DECRQM` 66 answers it, `DECSTR`/`RIS` clear it) and the keypad keeps sending what
  the key is — a digit with NumLock on, the navigation key with it off. The programs
  that ask for the mode cannot read the `ESC O` form: `xterm-256color` declares no
  `k0`..`k9`, so `zsh`'s line editor beeps at `ESC O w` and `vim` turns it into `7`.
  The system terminal this replaces (ghostty 1.3.1, measured with `cat -v` under
  `DECKPAM`) sends the digit and the navigation keysym too, so we do the same and
  accept the divergence from xterm.
- **LIM24 · The alternate keys of the kitty protocol exist for the ASCII letters only**:
  with flag 4, Shift+A is `CSI 97:65:97;2u` (key, shifted, base). A shifted punctuation
  mark stays single-field (`CSI 33;2u`), because the base of `!` is `1` on a US board
  and another key elsewhere — `winit` delivers the key already applied to the layout,
  and undoing that would need a layout table (`xkb`/`keymap`) of our own. Without flag 4
  the field is the post-Shift code (`CSI 65;2u`), which is what the protocol asks for.

## Interface

- **LIM25 · The notification list has no screen of its own.** The last eight, one per
  `(source, id)`, are kept and the debug socket's `notifications` verb is the only way
  to read them — the click channel that would need a surface is `B72`.
- **LIM26 · With a single tab, `progress_show = bar` draws nothing.** The 2 px bar lives
  on the bottom edge of the tab and of the workspace card, and with one tab there is no
  tab bar; `title` is the face that shows in every window.
- **LIM27 · An `OSC 8` link opens through `xdg-open`, and only for five schemes**
  (`http`, `https`, `file`, `ftp`, `mailto`). No portal, no D-Bus, no browser
  integration: the URI comes from the child, and anything else becomes a toast instead
  of a handler the desktop happened to register.
- **LIM28 · No expiry for an `OSC 0/2` title.** The tab shows it until another title
  arrives or the screen is reset (`RIS`): the terminal cannot know that the author of
  the title is gone, and the protocol's answer is the app pushing and popping it.
  An app that sets one and does not restore it leaves the tab frozen
  ([`EXTERNALS.md`](EXTERNALS.md)).
- **LIM29 · A picture reaches the clipboard up to 16 MB.** The X server takes one
  property transfer per request (`maximum request size`, 16 777 212 bytes on the
  servers measured), and neither clipboard crate implements `INCR` on the
  **serving** side — `arboard` only reads it. A PNG past that is refused with a
  notice instead of being copied into a clipboard that would paste nothing.
  Measured: 14.4 MB served, 17.6 MB never arrives.
