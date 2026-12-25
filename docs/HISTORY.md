# History

Concise history of past activities, newest first. A maximum of 125 words per
activity, title included, counted as whitespace-separated tokens.

## 2026-12-24 — the tab cwd is cached and sampled out of the frame

- `Tab` keeps `cwd_known`/`cwd_sampled`: `Tab::cwd()` reads only the cache, and
  `cwd_tick` asks `/proc` for the visible tabs (front workspace plus the active
  tab of each workspace) every 500 ms and immediately on tab/workspace switch or
  focus. The frame, the hit-test and the inheritance read the cache, and
  `Session::layout` samples every tab then falls back to it; a failed sample
  keeps the last known directory instead of `null`, and `restore_cwd` keeps the
  `is_dir` filter. Measured on 29 tabs/10 workspaces streaming: `/proc` calls
  1660/s (38.8/frame) before, 52/s (1.06/frame) after; strace 520/520.

## 2026-12-23 — a held drag follows the pointer outside the window

- `CursorLeft` dropped every press, chrome drag and selection, so entering the
  title-bar mid-drag ended it. X11's automatic grab still delivers motion and
  release outside (measured with `xev` on Xvfb): `App::pointer_held` keeps the
  gesture while any button is held, `Chrome::has_held` covers both owners, and
  `CursorLeft` only clears hover. Focus loss still calls `drop_pointer_state`.
  Xvfb probe: dragging the first tab above the window and across it outside
  reorders it, releasing above leaves no drag state, and a grid selection dragged
  past the right edge survives the leave.

## 2026-12-23 — the child hears the mouse only over the grid

- The empty tab bar, sidebar, padding, menu and notice leaked presses, wheel and
  `?1003` motion to a mouse-reporting child at clamped coordinates.
  `Hit::Padding` separates the window margin from `Hit::Grid`, `wheel_surface`
  routes the wheel by the scene hits, `motion_reaches_child` limits buttonless
  motion, and `press_route` gives only `Grid`/`Scrollbar` to `Child`;
  `press_card`/`press_tab` arm drag and double-click only for `Left`; releasing
  a local gesture over an open menu no longer drops the release. Xvfb probes:
  bar strip left/middle/wheel sent `0` bytes; sidebar/bar/padding motion sent
  `0`; middle drag left tab order unchanged while left drag reordered; menu
  release no longer moved the selection.

## 2026-12-23 — the sidebar as the fifth context of the menu

- Two decisions: an `Item` list hangs from a container as well as from an item,
  so the sidebar's empty area opens `SIDEBAR_MENU` (`New workspace` alone) and
  `Metrics::on_sidebar` is the one column bound; the background of a chrome
  (`Hit::Bar`/`Hit::Sidebar`) arms no selection. `press_route` is the one owner
  decision; `Chrome` keeps `Middle` on a card/tab at `mode != 0`. The code caught
  up with `FEATURES.md` ("the sidebar and the bar are always ours"). Xvfb probes:
  sidebar menu `items ["New workspace"]`, width `163.76` = `17 * 9.6328`;
  right click on the sidebar sent `0` bytes, grid cell `29;10` sent
  `\x1b[<2;30;11M`/`\x1b[<2;30;11m`; sidebar and bar drags left `sel` null,
  grid drag `[10,20]..[10,25]`.

## 2026-12-22 — mouse reporting per button, motion and pointer loss (`B103`)

- `B103`: `?1003` motion sent `35` even with a button held; `motion_button` now
  reports the child's held button (`LEFT` -> `32`) and `35` only with none.
  `Chrome` keeps each press's owner by button code (`Child`/`Ours`): releases
  pair per button, chrome/menu presses never leak `m`, and turning the mode off
  before release drops the hold. Focus loss and `CursorLeft` send one release
  per child-held button and clear local drags. Wheel dedup is per axis and per
  surface (`scroll_pair`, `child_wheel_pair`, `bar_wheel`/`card_wheel`).
  Pointer handling moved to `app/pointer.rs`; `app.rs` ceiling lowered to 3549.

## 2026-12-19 — the copy-mode search rides its tab and its generation

- The mode's own search now carries the tab and the `abs_gen` it was
  confirmed in: `n`/`N` do nothing in another tab, and a new generation
  (resize, alt-screen) discards it. Every tab/workspace switch closes
  the search bar, whose hits belong to the tab in front. The skip over
  retired hits is bounded at one turn of the hits — an all-dead cache
  cannot spin. `Enter` in copy-mode recomputes the hits, restores the
  exact position, and steps to the next match that still points at
  content; an empty query keeps the last search instead of shadowing it.

## 2026-12-18 — the copy-mode search keeps its place

- `n`/`N` took the bar's search only on the first press, and while the bar
  was open: search, dismiss, enter copy-mode, `n` did nothing. `Enter` now
  records the query as the last search, and `n`/`N` fall back to it when the
  bar is closed. Inside copy-mode `/` opens the search, `Enter` confirms it
  and steps to the next live match, and `n` walks from there. The search
  chord remains `Ctrl+Shift+F` in the config; `/` is a key of the mode.

## 2026-12-15 — SIGHUP and SIGINT exit without a dump

- `install_triggers` now handles `SIGHUP` and `SIGINT` with the same
  `AtomicBool` mechanism as `SIGTERM`, but without the post-mortem: a dump
  written to a terminal that is gone cannot be read, and the save comes first.
  `take_triggers` returns three flags. Checked on the bench: all three signals
  write `window.json`; only `SIGTERM` writes the dump.

## 2026-12-14 — the divider folds its drag into one resize per frame

- Each motion event ran a full `apply_size` (`resize_keep`, pty resize,
  reconfigure, frame) and kept the pointer position of its own moment. The
  events queue and the divider walked behind the hand at one cell per frame
  until it caught up. The drag marks the width now; `redraw` applies it once
  per frame from the newest mark. Measured on the bench: a 20-cell drag in
  350 ms had the divider on target 4 ms after the hand stopped.

## 2026-12-14 — dimmer divider, resize cursor on hover

- The divider's line was the full foreground — the starkest white on the
  screen. It is the ink pulled 30% towards the background now, 55% while the
  pointer stands on it or drags it, and the cursor becomes the resize arrow on
  both. Proven by pixel and by `XFixesGetCursorImage`: 64 idle, 118 hovered,
  a second glyph over the line that lasts the drag.
- A review round after it: the hover value is answered on every motion, the
  workspace switch re-answers it under a still pointer, and focus loss or the
  pointer leaving ends the drags — divider and scrollbar alike.

## 2026-12-14 — the sidebar resizes, the selection searches (`B101`, `B102`)

- `B101`: a one-cell divider between the sidebar and the grid — a vertical
  line in the grid's default foreground on its background — drags the sidebar
  in cells: at least 16 for it and 40 columns left to the grid while the window
  has them. The width persists in `window.json` and is fitted on reload.
- `B102`: a right click with a selection of up to 80 characters adds
  `Search web`, opening `https://google.com/search?q=<percent-encoded>`; runs of
  whitespace, selected line breaks included, collapse to one space. No word
  cap; the engine is fixed in the code, for now.

## 2026-12-14 — the click reads where the view draws (`B100`)

- The right click lost the picture the moment the view carried history: the
  painter draws `line + view_off`, the click asked `placement_at` with the raw
  viewport row — over a `pi` picture the menu answered only on the rows where
  the two boxes still overlapped, and scrolling moved one and not the other.
  `image_target` now subtracts `view_off`, and `Placement::visible` takes it
  too — it cut every `line < 0` as off view, so `Copy visible part` offered an
  empty rectangle over the same picture. A feed test holds the picture in the
  history and clicks where the view draws it; no display.
- `IMAGE_MAX` is the measured `maximum request size` (16 777 212), not the
  rounded 16 MiB: four bytes between them would still have been copied into a
  clipboard that pastes nothing.

## 2026-12-13 — the picture leaves the screen (`B100`)

- A right click over a picture offers `Copy image`: the bytes that arrived,
  untouched — for `f=100` already a PNG, so the paste is byte-identical to the
  file the child sent. `Copy visible part` appears only where the view cuts
  something off or the placement carries a crop: the left half of
  `tortty-64.png` came back 32×64, pixel for pixel. No picture, no rows.
- `clipboard-rs` without its `image` feature carries `image/png` from
  `set_buffer`: nothing new builds on Linux, and `arboard` keeps the PRIMARY,
  so the two selections do not compete.
- A PNG past 16 MB is refused: one X property transfer is the limit and neither
  crate serves `INCR` (`LIM29`).

## 2026-12-10 — the frame of the sandbox goes through shared memory (`B95` dropped)

- In the owner's sandbox the six colours of `mockups/b95-probe` stayed black; outside it the same llvmpipe painted them. The frame reaches the X server through `MIT-SHM`, and `bwrap --unshare-ipc` puts the client in a private IPC namespace, so the server answers `BadAccess` on `XShmAttach` (130, minor 1). A 40-line C probe: the attach is refused, the copy paints.
- The same `bwrap` without that flag — still no `/dev/dri` — paints on both backends: EGL and the Vulkan WSI present through the segment, GLX (`kitty`, `glxgears`), Java2D and GTK/cairo send the pixels through the protocol.
- The opcodes were wrong here and in `DEBUG.md`: `Present` 148, `DRI3` 149, `MIT-SHM` 130.

## 2026-12-09 — the icon keeps one size (`B87` dropped)

- `B87` wanted `_NET_WM_ICON` as a list of `(w, h, pixels…)` blocks so a HiDPI bar picks one instead of upscaling our 64. No `winit` writes it: 0.30's `Icon` is one image, and 0.31-beta/master only wrap it in `Arc<dyn IconProvider>` — X11 casts to a single `RgbaIcon`. `xlib_display`, the accessor the entry cited, is gone: the handles come from `raw_window_handle`.
- A list would cost `x11-dl`, an `XChangeProperty` and `unsafe` in the seam, for bar polish. The single-block alternative only moved the softness: a 128 sharpens 2× and softens 1×, 10.8% of the pixels differing from a native 32.
- Both refused: the entry left the queue, and `FEATURES.md` stopped calling it a limit.

## 2026-12-09 — the cat becomes vector

- The cat was a 300×340 PNG embedded in the SVG, soft above 256 px. `assets/tortty-face.svg` is the same face traced into 279 filled paths, inlined at `translate(23.25,19) scale(0.1116667,0.1117647)` — the exact placement it had (33.5×38), now sharp at every size.
- `tortty-64.png` re-rasterized: byte-identical to a fresh render of the new SVG. The window icon follows it through `include_bytes`, so it needs the rebuild `install.sh` does.
- What it costs: flat colour bands and no whiskers, visible from 128 px up — 7.3% of the pixels differ at 256 px. The ink stays at 98.4% on both axes.

## 2026-12-08 — the tab drag ends with its release (`B92`)

- With `mc` open (`?1000`) a release on the tab reached only the child-report arm, which cleared the sidebar claims and not `bar_press`: every motion after it kept reordering the tab with the button up.
- Both release paths now call one `release_chrome_drags` — the arms lived in two functions and had already drifted apart. The scrollbar claim, left behind the same way when a child enables `?1000` mid-drag, closes there too.
- No test: the release wiring only exists on `&mut App`, which needs an event loop and therefore a display, and there is no harness that builds one. The rule is stated in one function so the next arm cannot drift.

## 2026-12-08 — the icon fills its box

- The window floated inside the 64 px square (ink 94% wide, 81% tall): the taskbar reserves a square and shrinks what it receives, so an icon with margin looks smaller beside the ones without.
- The chrome is re-laid out coordinate by coordinate, no group transform (dots stay round, strokes keep their width): frame `1.5/61 rx 7.5` — ink `0.5..63.5`, 98.4% of the box, measured on the alpha bbox at 128 px — title 12.5, dots `cy 7.8 r 2.4`, chevron stroke 3.1, prompt bar at 51.5, the cat 38 tall centred on (40, 38).
- `tortty-64.png` re-rasterized from the new SVG: the window icon the app hands to the window manager is the embedded PNG, not the SVG.

## 2026-12-08 — a `file://` link needs a path (`B69`)

- `SCHEMES` promised `file://` and `valid()` never delivered it: the common form has no authority, so the empty host read as a missing host.
- The rule is one branch: `file://` links on its absolute path, and the path has to be one — a `?` or a `#` after the `//` is the scheme alone.
- Existence stays outside the core: the click hands the path to `xdg-open` as it is, and the toast says only that it was handed.
- A `file://` with a host is out: `xdg-open` resolves only `file:///` as a path.
- Tests: the absolute form, the scheme without case, and the forms that are not links.

## 2026-12-07 — the Windows word is quoted, not escaped (`B91`)

- `platform/windows.rs::shell_quote` left `cmd.exe`'s parsing alone: `(` and `)` went out bare, where the prompt reads them as metacharacters, and a `%name%` was typed in as an expansion. It was not under test.
- The rule lives in the core (`quote::posix`, `quote::cmd`) and the seam picks the dialect. `cmd` answers `Err` for a path with two `%`, so a refusal is said in a notice — and the word is decided before the temp file exists, so nothing leaks.
- Tests: the POSIX cases plus the `cmd` ones — `&`, `^`, parentheses, one `%` literal, a pair refused, and a trailing backslash run doubled as a run, since the command line halves it.

## 2026-12-07 — the menu row under the pointer is the buttons' step (`B82`)

- The menu ignored the pointer until the click: `menu()` filled a row only when the arrow keys set `hover`.
- The row takes the buttons' two steps: the surface one step off the grid, the row 14% further towards the ink, opaque, inset by the box's 1 px edge.
- The pointer's answer is a value with three states: the row, nothing (the gutter, or a row `Enter` cannot run — a dim row lit before, so `Enter` ran an index the user never saw), and the arrows' pick outside the box.
- On `Xvfb`: 2940 px in a 144x22 band; the dim rows and the gutter stay out.

## 2026-12-06 — the urgency hint stops when the window comes back (`B90`)

- tortty stayed bold in the taskbar after the first notification, and never plain again: `App::urgency` asks for `UserAttentionType::Informational`, which on X11 is only the `WM_HINTS` `UrgencyHint` bit, and `winit` sets that bit on the request and never on `FocusIn` — nothing put it out.
- `Focused(true)` now calls `attention_off()` (`request_user_attention(None)`), only while a demand stands, so nothing is re-written for free. The bit goes out on X11; on Wayland and Windows `winit` returns early (the compositor owns it there; in Windows the `FLASHW_TIMERNOFG` flash stops by itself once the window is in front). On `Xvfb`, `xprop WM_HINTS` said "the urgency hint bit is set" while unfocused, and nothing after the focus.

## 2026-12-06 — a refused picture is said by its failure, not by its id

- The notice carried the wire's id (`image 7: the picture did not decode`), so fifty broken pictures were fifty texts and fifty boxes of 10 s — eight minutes of screen spent hiding whatever came next, and the `(×N)` collapse never fired.
- `refuse_image` now says only the failure, in terms the owner can act on — `the picture did not decode (broken PNG)`, `raw data shorter than its size` — and the id goes to the log, area `image`. The format is the class, so the collapse counts the burst: on `Xvfb`, four iTerm images, two of them on screen, came out as one box, `Image refused (x2)`.

## 2026-12-06 — the tab the eye lands on is a visit

- Two paths changed what is in front without acknowledging it: `close_tab_at` moved `active` onto the neighbour, and `drop_empty_workspace` handed the slot to the workspace that followed. A badge on that tab stayed, and the derived card then read yellow over a tab the user was looking at.
- `close_tab_at` compares the tab's `id` before and after the removal and visits only when the eye really landed elsewhere — closing a neighbour must not acknowledge a badge nobody saw. `drop_empty_workspace` visits the tab it brings to the front, as `select_workspace` already did. Measured on `Xvfb`: `tabs_alert` `[true, false]` → one `Ctrl+Shift+W` → `[true]` for 800 ms, `[false]` after, and `cards_alert` never comes back.

## 2026-12-06 — the workspace card is read from the bell, not remembered

- The owner reported the asymmetry: a BEL in a hidden tab of the **workspace in front** left the tab's bell but never the card. `card_alert` was an event — set at arrival only when the workspace was parked, cleared on entry whatever tab was visited — so it also wore yellow over a workspace with nothing pending after a `Super+N` move.
- The flag is gone from `App`, `Workspace` and `PumpOut`: `card_alert(&tabs)` reads the marks, so the card says "this workspace holds a bell that waits" — wherever the notification arrived, until that very tab is visited. An echo (`Fading`, 800 ms) never lights it. Test: `the_card_is_read_from_the_marks_of_the_tabs`.

## 2026-12-06 — a 16-bit PNG was drawn as its own corner

- `pi` showed a screenshot inside tortty as its top-left quarter, striped blue: `decode_png` read every PNG as RGBA8, and 16-bit RGBA hands two bytes per sample. It was 352x356, 16-bit.
- `normalize_to_color8` now carries `STRIP_16` and `EXPAND` (`crates/app/src/img.rs`), so a 16-bit sample, a palette and a 1/2/4-bit gray arrive at eight bits; a table test pins each shape.
- The two holes it exposed: `s=`/`v=` beat the IHDR, storing one size and decoding another, and only sixel had a pixel cap. The header wins now, the cap is 8.5 M px for every protocol, and a picture the GPU cannot take is refused with a notice, once per `(id, version, frame)`.

## 2026-12-06 — the menu gutter is cells, on both axes

- `MENU_GUTTER` was a `usize` for the sides only, and `render.rs` drew the label at `x + cw` — one cell, hardcoded. A wider gutter therefore widened the box on the right and moved nothing: 4 cells looked like 1 on the left.
- Now `MENU_GUTTER_X`/`MENU_GUTTER_Y` are `f32` — 2 cells each side, half a cell above and below — and the painter takes its offset and its clip from the same number. A row keeps the height of one cell: half a cell of box is not leading.
- Measured on `Xvfb`: the card's menu went 190 → 213.53 px wide and 108.65 → 130.38 px tall, the label 1 → 2 cells in; its tests now derive the width from the labels instead of spelling 11 and 17.

## 2026-12-05 — the first row was the invisible tab's (`B89`)

- With one tab there is no bar (`bar_h` is `0`), but `Layout::build` still made a slot per tab at `[x, -bar, w, ch]` — with `bar = 0` that is exactly the first grid row. The painter already skipped the bar with one tab; the hit test did not, so the first line answered as `Hit::Tab(0)`.
- Measured: the right button there offered `New tab`/`Close tab` instead of the grid's menu, and no selection could start.
- Now `Metrics::bar == 0` builds no slot and a test keeps the press on `Hit::Grid`. After: `Shift`+drag on the first row selects, the plain drag is the child's, the menu is the grid's.

## 2026-12-05 — `Shift` takes the mouse back from a child (`B88`)

- With `?1000`/`?1002`/`?1003` active only `Alt+Left` answered, so a drag over `htop` or `mc` selected nothing and copying needed a chord of this project's own.
- One pure rule (`escapes_child`) at the press: `Shift` takes any button — the selection on `Left`, the menu on `Right`, the paste on `Middle` — while `Alt` keeps the left one for the block. A press we consumed takes its own release (`press_ours`); the wheel stays the child's.
- Measured on `Xvfb` with `xdotool` and the socket: mouse mode on, `Shift`+drag selects the text and the child receives **no** mouse byte; `Alt`+drag is still a block; `Shift`+right opens the grid's menu; `Shift`+middle pastes. `LIM19` left `LIMITATIONS.md`.

## 2026-12-04 — limits: the ruler is the deviation

- A limitation is a deviation from three sources: the core of a terminal (text in, text out), what tortty declares (`TERM`, the protocols it accepts), and the behavior it establishes itself. Absence outside those is an addition, even when every other terminal has it.
- Entries carry `LIM<n>`, one behavior each; `Platform` split per OS; `NOTIFICATIONS_REFACTOR.md` and the draft `limitations.txt` deleted, their `D-Bus` refusal moved to `VT.md`, where the escapes it explains live.
- `B84` dismissed: ending the search on the line it found is the behavior, not a defect.

## 2026-12-03 — a 4K resize killed the app: the device capped at 2048 px
- `Surface::configure` → `Validation Error … Requested was (3838, 2129), maximum extent for either dimension is 2048`: `wgpu` turns that into a **panic**, so a wrong limit kills it. The limit came from `downlevel_defaults()` (2048); the adapter (RADV RENOIR) has 16384.
- Fix: `downlevel_defaults().using_resolution(adapter.limits())` — downlevel elsewhere, the adapter's resolution for textures; the atlas stays `ATLAS_SIZE`, a glyph shelf, not the window.
- Verified: reproduced on the owner's display, then maximized on the release build with `wmctrl` — alive at 3840x2129; `Xvfb` gave 341x99, `drawn`, `skips` 0.
- Ceiling: past the adapter's 16384 px it is still a validation error, not a scaled draw — no real display reaches it.

## 2026-11-29 — the 133 clock is the `C`, not the `B`
- `shell_notify_secs` counted from `133;B` with `133;C` as fallback, so typing time was billed to the command: a prompt idle 20 s before a 1 s `ls` notified 21 s, and the more you think the worse the lie.
- The clock is now the `C` alone: `B` ends the prompt, `C` says it runs; a `D` with no `C` has no duration, and no duration is silence.
- Measured: idle 6 s then `sleep 3` notifies `exit 0 · 3.0 s`; the old clock said ~9.0 s. Tests: `the_clock_is_the_c_and_not_the_b`, `a_b_without_a_c_starts_no_clock`.
- The same round gave `~/.zshrc` (backed up) the four marks; `ctrl+shift+up/down` walks prompts (view_off 0 → 2 → 4 → 6).

## 2026-11-29 — the window list draws the cat, because the icon travels in the binary
- The taskbar showed a generic glyph with `tortty.svg` and the `.desktop` installed: the MATE list draws `_NET_WM_ICON`, a window property, and tortty published none — measured beside a `virt-manager` that had it.
- `assets/tortty-64.png` (64x64 RGBA, from the same SVG via librsvg) is carried in the binary and set through `platform::window_icon`: `winit` writes `_NET_WM_ICON` on X11, `WM_SETICON` on Windows, nothing on Wayland.
- The PNG decoder moved to `crates/app/src/img.rs`: the kitty path and the icon need the same PNG-to-RGBA8.
- Proven: `xprop _NET_WM_ICON` returns `64, 64` and 4096 values matching the PNG exactly (4096/4096, non-premultiplied ARGB); a screenshot shows the cat beside the old instance's generic glyph.

## 2026-11-29 — the icon is the calico cat, and gdk-pixbuf only looks at 256 bytes
- the owner's illustration replaced it, cropped to the head and flush with the frame, so the crop hides in it. The cat is a bitmap at 134x152 px, 1:1 on a 256 px icon.
- The first version was invisible: `gdk-pixbuf` sniffs the first 256 bytes for `<svg`, and a four-line comment pushed the tag to byte 380 — `<svg` at 240 loads, at 260 says `Unrecognized image file format`. The file now starts with `<svg`.
- Source kept as `assets/tortty-face.png` (300x340, alpha); a 512 px embed measured 171 KB against 55 KB for 256.
- Verified through `Gtk.IconTheme.load_icon("tortty", s)` for 16...256 px, after `gtk-update-icon-cache`.

## 2026-11-29 — a copy that does not land says so, and says it once
- Without `DISPLAY` there is no clipboard (`arboard` speaks X11) and the failure was invisible: the chord looked like it worked, and the text was gone at the paste.
- Who asked decides the volume. A key press gets the box (`Copy`, `Copy output`, `Paste`); a drag's `PRIMARY` or a program's `OSC 52` gets one log line (`clip`), the first time only — `Clip::Wrote::{Yes, FailedFirst, FailedAgain}`.
- An empty clipboard stays quiet and is not an error; an absent one speaks (`Clip::available`).
- Proven in the Wayland guest with `DISPLAY` unset: `Ctrl+Shift+V` raised `Paste`, copy-mode's `y` raised `Copy`, two `OSC 52` left exactly one `clip` line.

## 2026-11-29 — Wayland, exercised at last (`M-AB`), and the window gets its id
- A GNOME/mutter guest (Ubuntu 26.04, virgl) driven over SSH measured the four: the Adwaita decorations carry the live title; focus arrives both ways (`CSI I`/`CSI O` with `?1004h`); the position is the compositor's; the clipboard works through `XWayland`.
- Keyboard and wheel arrive, and the app presents on `Gl virgl`; `M-AB` left the queue.
- Bug: the `app_id` was never set — `winit` writes it only when the platform name is present, and the seam called the X11 extension alone. On Wayland `tortty.desktop` is matched by `app_id`, the counterpart of `WM_CLASS`.
- The installer ran in a guest with no `cargo`: `--from-release` (checksum verified), `--check`, `--uninstall` and back.

## 2026-11-27 — a unit of finger travel pays 3 lines everywhere (`B86`)
- Swipe measured ~60 lines: the touchpad arrives as fractions of a unit, and the 3× only paid the exact detent.
- Fix: the 3× extends to the fractions — 3 lines on the scrollback, 3 arrows on the alt screen; the mouse-reporting child keeps 1 press per notch, a protocol count (`B40`), not a speed. `wheel_lines` died into the shared `wheel_notches`, closing a hole: the scrollback had no press/release dedup and paid 6 lines a click against 3.
- Runtime 3.0 lines/click, the swipe at ≈180; the owner then asked ×4 on the touchpad and it was kept (`TOUCHPAD_LINES = 4.0`, detent at 3, swipe ≈240).

## 2026-11-27 — the wheel belongs to the pager on the alt screen (`B85`)
- Under Xvfb: `less` without `--mouse` never asks `?1000`, so no wheel byte reached it; with `--mouse` the path is good (5 clicks = 5 lines); and `view_off` was not reset on the alt screen, so `less` opened over the history and the wheel scrolled that.
- Fixes, both app-side: `Tab::alt_flip` returns `view_off` to the live screen on any flip; `on_wheel` on the alt screen without mouse mode sends arrows (`CSI A/B`, DECCKM, one per notch) — xterm's `alternateScroll`. Copy-mode excepted.
- Verified: history at `view_off` 33, `less` on the pager (`001`), 20 wheel-downs to `026`, `view_off` 0. The scrollbar also hid.

## 2026-11-27 — the inactive button gets a body, and the pointer a shade
- The inactive tab/card had colours on loan — label in slot 8, body indistinguishable from the bar's black. Now `INK_INACTIVE` is a fixed `#7f7f7f`, and the body is `color0` pulled 14% towards it: `#121212`.
- Hover pulls the body 14% more, `#212121`. The app keeps the pointer's last `chrome::Hit`: only a changed answer that crosses an edge asks for the frame (`hover_draws`), so motion over the grid never redraws.
- Verified in pixels: `#121212` at rest, `#212121` under the pointer, label `#7f7f7f` in both; selected (`#0f3d22`) and alert (`color3`) untouched. Tests: `the_button_body_is_two_steps_of_the_same_mix`, `the_hover_frame_follows_the_pointer_crossing_a_button`.

## 2026-11-27 — copy-mode: the keyboard learns to select
- `copy_mode` (`Ctrl+Shift+[`, toggles): a cursor over grid and scrollback (the selection's own absolute coordinate), `Space` anchors, `v` takes whole lines, `y` copies and leaves, `n`/`N` walk the last search, `Home`/`End`/`PgUp`/`PgDn` move further.
- The mode is **modal for real**: every real key is eaten before the encoder, . The chords stay with the app, so `Ctrl+Shift+F` opens the search from inside the mode and `n`/`N` walk it after `Esc` (the mode keeps the query).
- It draws with the selection's ink: the span it holds **is** `Tab::sel` — cursor alone, anchor to cursor, or a full-width block — the renderer learned nothing and mouse and keyboard share one truth; switching tab or workspace leaves it.

## 2026-11-27 — the command's output alone in its own viewer

- `B79` closed. `view_output` (`Ctrl+Shift+Alt+O`, factory): the same range `copy_output` takes (`C`…`D`, or to the last line alive while the command runs), dumped by the same walk, handed to the same primitive (`B81`) — the work of this one was only the seed and the chord, as the backlog had promised.
- The walk behind `snapshot`/`dump` learned a range: `dump_span(t, span, colour)` walks the span's absolute rows and nothing else — before and after stay out, the colour contract is the same one.
- One new core test (the span dump takes only the range, colour/plain both); the keymap gains `view_output`.

## 2026-11-27 — the last command's output on the clipboard
- `B78` closed. `copy_output` (`Ctrl+Shift+Y`, factory): the range the `OSC 133` marks name — from the last `C` to the `D` that follows, or to the last line alive while the command runs — extracted by the selection's own road (`span_text`: soft wrap whole, padding trimmed) onto `CLIPBOARD` **and** `PRIMARY`.
- Two corrections the marks dictated: the shell draws the next prompt on the line it marked `D`, so the range stops **before** the next `A`; and a trailing blank line is padding, not a paragraph. A dead mark means `None`.
- No marks, no copy: the toast says the shell sends no `OSC 133` . Three core tests (`output_span_tests`).

## 2026-11-27 — the viewer tab, and the scrollback frozen in it
- `B81` + `B77` closed. The **primitive**: bytes to a temp file, a tab running the pager on it (`return_to` the origin, the road `open_config` proved with `$EDITOR`), the temp dying with the tab (`Tab::temp`). The **contract** is `platform::pager()`: `$PAGER` unset → our `less -R` on a dump that keeps the output's colour; `$PAGER` set → the owner's pager, on a **plain** dump — escapes in a pager we did not pick break search.
- The dump is the snapshot walk retold for a human: `\n` between rows, `SGR`/links only when the reader speaks them (`Term::dump(colour)`).
- `view_scrollback` (`Ctrl+Shift+O`) dumps the whole cap plus the screen. Windows: `$PAGER` or `more`, plain in both.

## 2026-11-27 — a rewritten line drops the selection whole
- The anchors are absolute on purpose, but nothing watched the **mutation**: a `\r` progress line or a TUI write inside the selection left it pointing at text the screen no longer showed, and the copy lied.
- The core keeps a **write record**: the absolute lines written since the last `feed` (`Term::written`, capped). The pump clears it before the feed and asks `lines_written_under(span)` after: one hit drops the selection **whole** — the alt-buffer contract.
- Not a write: full-screen scrolling, where the content keeps its line and the selection follows it, nor the blank row a scroll leaves. A write: cells, `EL`/`ECH`/`ED`, `ICH`/`DCH` and region shifts (`IL`/`DL`). Three core tests.

## 2026-11-26 — a fourth shade for the toast, and the two modes name themselves
- `Severity::Info`: blue (`Idx(4)`) on the border and the left strip, and the 3 s of a receipt. The fill stays the theme's background for every shade, so a level is an accent, never a surface.
- The colour judges nothing: slots 2, 3 and 1 already mean good, attention and bad, and a mode announcing itself cannot borrow any of them.
- Copy-mode raises `Copy mode` on entry (the keys changed hands) and the scrollback viewer `Scrollback viewer` in the new tab; both title-only, one line.
- Tests: the info slot and its log level, the one-line box, and info living 3 s. `docs/FEATURES.md` states the four shades.

## 2026-11-26 — the chord is named by the keycap of the layout, not by the US index
- On ABNT2 with `tools/show-keys`: the key printed `[` arrives as `Char("{")` with `ctrl+shift` and as the US index `BracketRight` — `winit`'s `physical` is a position index with American names, so a chord matched by it is US-only.
- `unshift` is `key_without_modifiers` (xkbcommon's level-0 keysym) and it said `[`; it became `platform::keycap` — Linux and macOS answer it, Windows has no such extension and returns `None`.
- `KeyIn::chord` prefers the keycap under `Ctrl`/`Alt`/`Super`; the US index is the fallback (dead keys, Windows, multi-character results). Without a shortcut modifier the character still wins.
- Three tests. `docs/CONFIG.md` states the rule, `docs/DEBUG.md` documents the tool.

## 2026-11-26 — the cursor becomes a widget, and copy-mode owns it
- `chrome::Cursor` is **one** cursor with two owners: `program(metrics, term, shape)` for the child's cell and `at(metrics, anchor, scrolled, view_off, shape)` for a mode that takes it over. Both give the same rectangle, so the painter has one path; the shape resolution (`CSI 6 q` before the config's `cursor_shape`) moved to the app.
- Copy-mode takes the cursor while it lasts: the child's hides, the mode's blinks at its anchor — always, whatever `cursor_blink` says, — a mode indicator, not the terminal's cursor.
- The selection exists only **after `Space`**: painting `Tab::sel` on the cursor's cell swallowed it and its blink. `CopyMode::selection` is the drawn span; `span` answers what `y` copies.

## 2026-11-26 — the shortcut chord reads the keycap, not the shifted character

- Copy-mode's `ctrl+shift+[` never matched on the real keyboard: with Shift
  held, winit reports the key as `Character("{")` and the chord was looked up
  with the shifted character. The digits already took the physical key under a
  shortcut modifier (I16); the punctuation now does the same — `glyph_of`
  translates the physical code (letters and the punctuation keys the config
  names) and `KeyIn::chord` prefers it under `Ctrl`/`Alt`/`Super`. Without a
  shortcut modifier nothing changes: the character is the truth.
- Two tests: the chord under a shortcut is the keycap; without a shortcut the
  character wins. Verified with xdotool under Xvfb: `ctrl+shift+bracketleft`
  enters the mode and the child sees none of the movement keys.

## 2026-11-26 — the pen reads back, and the documented separator is taken

Two divergences the siblings reported (measured against the reference):
the `DECRQSS` `m` reply compressed a palette colour beyond the bright eight
into one impossible SGR number (`48;5;200` answered as `292` — not a valid
SGR parameter, nothing can read it back); it now reports `38/48;5;n`, a form
that plays back. And `XTGETTCAP` only took the separator encoded into the
hex (`436F3B544E`); the documented form — a literal `;` between the hex
names (`436F;544E`) — is accepted now too, and a token that is not hex no
longer sinks the names beside it.

## 2026-11-25 — kitty notifications, phase one (`B72`)
- `OSC 99` parses: `p=title`/`p=body` kept apart, chunked assembly under one `i` (`d=0` holds, `d=1` displays), base64 through the permissive engine, the spec's caps (2048 plain / 4096 encoded, plus the assembled whole and the pending map, so an id that never finishes cannot rent memory), update in place by id.
- The lifecycle that needs no click: `p=close` retires the entry and kills a held assembly, `p=alive` replies with the ids, `p=?` answers `p=title,body:o=always` — the OSC family's first reply. A `RIS` kills half-assembled chunks; delivered notifications survive it.
- The click side (`a=report`, `c=1`) stays in the backlog (`B72`, rewritten): it needs a click surface and the tab that owns the id.

## 2026-11-25 — the rename gets an action, and no chord (B70)

- `ws_rename` joins the keymap (`Action::ALL`, `map ws_rename` in the config): it opens the rename of the workspace in front, the same inline editor the card's context menu and the double click already open. Deliberately **no default chord** — a factory key here is a key the child program may be owed (`F2` is `mc`'s user menu; the Java port paid for that). The reachability test now swears the absence: the one action a default is forbidden to bind.

## 2026-11-25 — the bar follows the newest in-flight record (B75)

- `Status::bar()` answers the record the progress display follows: the newest one still in flight, not the root only. A program that names its parts (`build`, `test`, `deploy`) now gets progress all the same — the last that reported owns the bar, an older in-flight lane comes back when the newer finishes, and `progress_show = title` follows the same record so title and bar never disagree. No stacking: the cheap answer to "which of three lanes wins" (`docs/BACKLOG.md` had it queued as a drawing decision).

## 2026-11-25 — the emulation speaks: trace events to the log
- The core accumulates a bounded ring of trace events (`crates/core/src/trace.rs`, 64 max — a full ring forgets the oldest, and the parser never stops for lack of a consumer): every `9;4` form with **why** it was applied, repeated, locked or unknown, every notification entering the list, every `7501` report that changed nothing, every `133;A`.
- Born from the owner's challenge that an emulator silent about its decisions is strange; the answer landed on the drained ring, the codebase's own idiom (`take_sync_closed`).
- Regression tests: the trace says why a form was refused (the lock that killed the keepalive used to be invisible), and an undrained ring never stops the emulation.

## 2026-11-25 — the entry of progress is faithful to the wire

- The `9;4` lock was `seen` forever: one real `7501` (a pi's startup `idle`) killed the keepalive — and its `0` — for the whole tab. It is now the rich report itself: in flight with a `kind`, exactly what a mapped `9;4` would wipe, gone with the records.
- `9;4;2` keeps the percentage the program gave instead of stuffing `100` into the record (an error draws no bar either way); a digit state the terminal does not know is dropped whole — the gate is explicit, never guessed as busy.
- Regression test with the owner's sequence: `9;4;3` → `7501 working` → `7501 done` → `9;4;3` paints again. 290 core tests.

## 2026-11-25 — the chrome gets its own colours

- Colour round with the owner (swatches in a throwaway `/tmp` page, discussion first): the selected tab and card wear `#0f3d22` with pure-white text instead of the theme inversion; the bar is one light tone per state (`#4ade80` ok, `#fcd34d` paused/blocked, `#f87171` error, `#22d3ee` indeterminate, all opaque).
- Bug fixed on the way: on an alerting card the bar turned `over` (the dark grid background — invisible on the dark card); it keeps the state's colour now, like the tab always did, and the yellow text keeps priority over the white.

## 2026-11-24 — notifications: one state, two destinations
- **progress** is a state (drawn the same wherever you are, gone by itself, never asks for you) and **notification** is a call (its life depends on where the user is).
- `State` became a **table row** (`bits()`: in flight / asks for you) with a new `paused`; `idle` asks for you now, and a repeated report stays silent.
- Wire fixes: `9;4;2`/`4` notify now (they were swallowed), and `9;4;0` removes the record, not only the bar.
- `notif_text`/`notif_state`/`notif_title` became `notif::List`: eight entries per tab, one per `(source, id)`, `title`/`body` apart; the chip and the toast are gone, the bell has a single life decided by presence.

## 2026-11-24 — a finished command notifies, and the DCS answers back
- `RIS` after a notification hung the tab: `reset` rebuilt the `Term` and rewound `bells`/`notifs` to zero, while the app follows them with `while seen != count` — ~2^32 laps. Fix: the unseen state survives the reset; two regression tests.
- `133;D` is a notification now (`B74`): a command past `shell_notify_secs` (10 s) notifies. A long failure shows red (`exit 2 · 32.0 s`); `none`/`off`/`0` turns it off.
- `DECRQSS`/`XTGETTCAP` answer (`B73`): `m`, `r`, `SP q`, and `Co` = 256, `TN` = tortty, `RGB` = 8; everything else gets the standard negative. Key names are refused on purpose — a static answer would lie.
- Twelve new core tests; `CONFIG.md` and `VT.md` updated.

## 2026-11-24 — the last `kitty` chunk may arrive without its `=`
- `iicat.sh mario_face.png` answered `EINVAL:base64`: `kitten icat` cuts the base64 at 4096 characters and **drops the trailing `=`** (the length comes from `S=`), and the last piece of a 55 354-byte PNG is 78 characters — 78 % 4 = 2, read as a group of four cut short.
- Fix: the **last** piece goes to the decoder whole, which already takes an unpadded string; the pieces before keep decoding by group of four, handing it on. A single leftover character is still refused.
- Proof under `Xvfb` with `zsh -f -i` and the real client: before, `images=0` and `EINVAL:base64`; after, `images=1`, the picture placed, prompt clean. Two new tests in `graphics.rs`.

## 2026-11-22 — the config editor opens beside the tab it came from
- Ctrl+Shift+F2 opened the config at the end of the bar; it now opens right after the current tab, and the view returns to that tab when the editor exits.
- The origin travels as an `id`, not an index: removing the tab moves every index to its right.
- A tab the user has already looked away from pulls nobody. On Xvfb: 5 tabs, editor from tab 1, `active` 2, back to 1; on tab 4, `active` stayed.
- Build: `rustc` 1.100 bundles `rust-lld`, so a `mold` on `PATH` never runs (0.09 s per link either way); an edit loop needs `cargo check -p tortty` (2 s).

## 2026-11-22 — the debug profile keeps the line table only
- `target/` reached 52 GB because cargo never overwrites an artifact whose identity hash changed, and the version bump changes it: every commit with code left a new 230 MB copy behind.
- `[profile.dev] debug = 1`: the binary goes from 241.5 MB to 142.7 MB (`.debug_info` 69.2 → 11.1 MB) and a cold build of the tree from ~2 min to 35.6 s; backtraces still print `file:line`.
- Measured on the bump commit: +225 MB and +4.8 s, against +370 MB and +17.5 s with full DWARF.
- The surgical prune is `cargo clean -p tortty` — 3.4 s to rebuild, the dependencies stay — against 36 s for a full `cargo clean`.

## 2026-11-22 — the version bump is part of the artifact identity
- Cargo never overwrites an artifact whose identity hash changed, and the version is in that hash: a patch bump in every code commit pushed `target/` to 52 GB, one full copy of the binary per version.
- The bump moved to release time, in the commit the tag names (`make-release.sh` refuses a tag that exists), so a code commit overwrites the same paths: measured 0 MB.
- `tools/target-prune.sh` handles what is left at each release: `cargo clean -p` on the crates read from `crates/*/Cargo.toml`, never on the dependencies, whose identity `Cargo.lock` pins.
- Measured on a two-version tree: 635 MiB back, 4.9 s to rebuild.

## 2026-11-22 — tortty runs on Windows (minimal)
- `platform/windows.rs` written and measured that day, cross-built with `gcc-mingw-w64-x86-64` into the Windows 10 21H2 guest (19044). The seam was the whole obstacle; with it in place the feature code compiled unchanged.
- Measured in the guest: `--selftest` **33/33**, `cmd.exe` drawing through ConPTY, `ver` and `dir C:\` answered, adapter `Dx12 Microsoft Basic Render Driver` (WARP, software), font `Consolas 16.00px`.
- Two checks failed first, wrong about the system: they compared `font_family` against the literal `Monospace`, which only Linux declares.
- The seam gained `has_debug_socket()`, so the self test asks before checking a socket that cannot exist,.
- Refused with a reason: the debug socket, `SIGHUP`, the child cwd, the signals, the X11 id and `WM_CLASS`, civil time.

## 2026-11-20 — a tab at home says `~`
- The title tortty invents for a directory read `jose` at the home folder; it reads `~` now.
- Only the artificial title changed: `basename` stays the answer elsewhere (`/home/user/project` is `project`), and the root says `/` instead of falling back to `tortty`.
- A title the program sends through `OSC 0/2` is taken as it arrives — tortty does not rewrite what somebody else wrote.
- `dir_title()` compares the home as a `Path`, so a trailing slash does not hide it and `/home/user2` is a different directory (test `a_directory_in_the_title_says_where_it_is`).
- Measured with `xdotool getwindowname`: `~ — tortty` at home, `tortty — tortty` in the repo, `/ — tortty` at the root.

## 2026-11-19 — the installer through `curl | bash` (`B71`)
- `install.sh --from-release` had been dead since 2026-11-04: the rename in `3360ed1` left `tag="v$ver"` pointing at a variable nobody assigned, and `set -u` killed the script before the network — nobody saw it because there was never a release.
- A pipe has no `Cargo.toml`: `version()` answered `0.0.0` and the script asked GitHub for a `v0.0.0` release. Now `latest_tag()` reads the `Location` of `/releases/latest` when there is no checkout.
- `--dry-run` still downloaded, because `fetch_release` called `curl` outside the `run` wrapper; it now stops at the URL.
- Measured: `cat install.sh | bash` asks for `v1.0.117`, `latest_tag()` proven against `cli/cli` (`v2.105.0`), and the `--binary`/`--check`/`--uninstall` round-trip stays green.

## 2026-11-19 — the package name speaks to whoever installs
- `tortty-<version>-x86_64-unknown-linux-gnu.tar.gz` was compiler output in a place a person reads: `unknown` is the vendor slot of a machine with no vendor, `gnu` the C library.
- The name now says the system and the machine — `tortty-<version>-linux-x86_64.tar.gz` — from a table in `tools/targets.sh`.
- `install.sh` carries the same table on purpose, so `tools/targets-check.sh` compares the two machine by machine as a `quality-check.sh` step: a drifted copy used to surface as a 404 at install time.
- The icon now travels inside the package (`tortty.svg`, 901 B): `install.sh` fetched it from `raw.githubusercontent.com/.../main/`.
- Measured: `build-release.sh --skip-build` writes `tortty-1.0.117-linux-x86_64.tar.gz`, `install.sh --from-release` asks for that URL, and `linux-arm64` on one side makes the check exit 1.

## 2026-11-17 — CI green, and the clock from 5m27 to ~1m49
- Three red runs with one common cause: the CI did not measure the same compiler as the hook. Without `rust-toolchain.toml` the runner installed `stable` (1.100.0) while the laptop ran 1.99.1, and 1.100 brought new lints (`map_unwrap_or`, `needless_range_loop`). The compiler is pinned now.
- `tools/quality-check.sh` gained `--only <steps>` and the steps run as three parallel jobs plus `seam`, with a cache key per job and `concurrency` cancelling a superseded run: 5m27 → **2m51** (run 44005324723), then **2m12** warm.
- `seam` had no `rust-cache`: adding `Swatinem/rust-cache` with its own key took it from 2m02 to 36 s and the run to **1m49** — the floor is `build`, a real `--release` compile.

## 2026-11-17 — a URL printed as text is a link (`B69`)
- `OSC 8` is the only way a cell *states* a link, and `git log`, `cargo` and `grep` do not: they print text, so `link: None`, no underline and **Open link** disabled. `crates/core/src/links.rs` reads that text when somebody asks (Ctrl held, a click, the menu), over the rows in sight — nothing stored per cell, `feed` unchanged. `Row.wrapped` joins a URL cut by the right edge; a hard newline does not.
- Measured on Xvfb: Ctrl changed **202 px in a 1-px-tall band**, exactly the 21 cells of `https://example.com/x`, byte-identical when released; the menu over that cell had `Open link` enabled, over `see` disabled.

## 2026-11-17 — the toast says the state, and who asked (`B47`)
- The notification path passed a fixed `Severity::Ok`, so `blocked` and `error` came out green like a receipt, and the state lived only inside the detail text. Now `OSC 7501` leaves the state in the `Term` (`notif_state`/`notif_title`) and the toast colours by it — `done` green, `blocked` yellow, `error` red, the same three shades as the tab bar — with the title `state · app` and the message alone in the detail. `OSC 9`/`777` have no state and stay a green `Notification`.
- Measured on Xvfb: `toast: Warn blocked · test — Test blocked` with a `(255,255,0)` border and `toast: Err error · cargo — boom` with `(255,0,0)`.

## 2026-11-17 — where the state sits on the screen: `status_show`
- The `OSC 7501` state only appeared in the toast, and in a one-tab theme not even the tab bar exists: past 8 s, nothing witnessed `working`/`blocked`.
- The key `status_show` picks the form: `chip` (default) draws `[ blocked · git ]` on the last grid row in the state's colour; `tab` writes `● blocked` in the tab label and the card; `none` leaves only the 2 px bar.
- Measured on Xvfb with two tabs and the toast gone: `chip` → 480 yellow px on the last row and 192 on the bar; `tab` → 386 px on the bar and 0 on the row; `none` → 192 px.

## 2026-11-17 — the state chip dismisses on a click (`B47`)
- `done` and `error` have no deadline — the spec says to keep them for the user to find — and in the `chip` form that was a chip forever on the last row. A click on it now drops the record; a new report brings it back.
- The chip's box left the renderer for `chrome::StateChip`, so the drawing and the click read the same numbers (`M-Q`). On Xvfb the rectangle that changes when it goes is `414,242 154x19` — exactly the box the click uses.

## 2026-11-17 — `status_show` swapped with the app running
- The renderer kept `status_show` in a field, and the config reload called `apply_layout`, which did not know it: saving `status_show tab` left the chip on screen with the tab label already marked — config and screen disagreeing. The same hole held for `bold_as_bright`, read only when the renderer was built. `apply_layout` now carries both, and the ink change invalidates the cached lines (`theme_gen`).
- Measured on Xvfb with the app running: before saving, `state` said `chip` and the last row had 480 yellow px; after adding `status_show tab`, `state` says `tab`, the row has 0 and the bar went from 192 to 386 px (the label `● blocked 1 tortty`).

## 2026-11-17 — the toast and the scrollbar join the chrome scene
- `chrome.rs` claimed every overlay is laid out once, and for two it was false: the toast computed its box **inside the drawing** and left the rectangle in a renderer field, and the scrollbar's geometry was written twice — thumb height (`max(12)`), fraction, place — in window px for the click and in origin space for the painter.
- `chrome::Toast` owns the wrapped text, the width (which **is** the text), the box and each line's place; `chrome::Scrollbar` owns the track, the thumb, the click target (the strip **plus** the gap to the edge) and the offset. The renderer's `toast_rect` is gone; the drawn box is `147.31,142.25 187.02x53.25`, the same rectangle the click uses.

## 2026-11-17 — one place decides what the pointer hit
- The chrome geometry was already one; the **order** was not. `render::build` called things in one sequence and `on_mouse_input` tested in another, written by hand: toast, chip, menu, card, tab… Two orders for the same boxes, kept in sync by reading.
- `chrome::Scene` + `chrome::Hit`: one value per press, built on demand with the same functions that draw, answering `MenuRow(i)`, `Menu`, `Toast`, `Chip`, `Card(i)`, `Tab(i)`, `Bar`, `Scrollbar` or `Grid` **in reverse drawing order** — the menu, painted last, is asked first. The app is a `match` over it; `open_menu` and `select_input` take the `Hit` instead of recomputing the context.

## 2026-11-17 — the log speaks one language
- `crates/app/src/log.rs` (`log::line(level, area, message)`): four fixed-width columns — local time with ms, `err|warn|info`, a one-word area — in place of twelve `logln` with grammars of their own.
- Local time needs the offset: `platform::utc_offset_secs()` (`localtime_r`, the project's third `unsafe`); `epoch` and `tz` in the prologue, rewritten on every file open, give the instant without guessing.
- Only what happened: `ed2×1 home×1` instead of eleven `×0`, `hist N` and `pushed N` separated; the `toast` line inherits the box's severity. The log opens before the GPU and the socket, and the prologue comes first — `debug socket:` used to fall into the void.

## 2026-11-17 — the tests' fonts travel with the code
- One CI run took 18 min because `fonts-noto-cjk` (61.2 MB) arrived at 59 kB/s from the mirror, while the other three jobs took 28-77 s each: the bottleneck was a download, not compilation.
- `crates/app/test-assets/` holds four subsets from now on (52 KB together) — DejaVu Sans Mono, DejaVu Sans, Noto Sans CJK SC and Noto Color Emoji — and `Fonts::from_db` lets the test build its own database instead of reading the system.
- Proof: with `/usr/share/fonts` empty (namespace), all 151 app tests pass, and the CI `test` job installs no font package at all. Licenses in `test-assets/LICENSE`.

## 2026-11-16 — `font_family` is a list
- The value is a fallback order now — `Cascadia Mono, Consolas` — and the first **installed** name wins, so one template serves Windows 11 (Cascadia ships with Windows Terminal) and the measured Windows 10 21H2, which has neither.
- The defect: with the family absent the code still asked for bold and italic **by that absent name**, so the text lost weight and slant; styles now come from the family really found. Measured: `Tortty Nao Existe, Liberation Mono` lands on Liberation (11.202×21.146), not DejaVu (11.238×21.729).
- A generic name inside the list (`Monospace`) ends the walk on the preference chain; no comma is the old single name; empty entries are skipped.

## 2026-11-16 — the `platform` seam
- The OS-naming code left `debugsock`, `state`, `pty`, `main`, `app` and `xguard` for `crates/app/src/platform/`: the app asks for a **capability** (`try_lock`, `hangup`, `shell_quote`, `open_uri`, `child_cwd`, `install_triggers`, `name_window`, `runtime_dir`) and the system is named in one module.
- Measured before: 35 compile errors for `x86_64-pc-windows-gnu` and 4 for `x86_64-apple-darwin`. After: **1 and 1** — the seam's `compile_error!`, which says only Linux is measured and points at `M-X`/`M-Y`.
- The 4 macOS errors are why the implementation is named `linux` and not `unix`: `libc::ucred`, `SO_PEERCRED` and `winit::platform::x11` do not exist there. The ruler is `tools/platform-gate.sh`, a step of `quality-check.sh`, failing on `libc::`, `windows_sys::` or `winit::platform::` outside the seam.

## 2026-11-16 — the tree was cleaned for a public reading
- Audited the repo before opening it: **no credential, key or token was ever committed** (checked by `git log --diff-filter=A`, not only by the tree), so nothing had to be rotated.
- Three **vim swap files were tracked** (`.swm`, `.swn`, `.swo`): their header reads `user`/`host`/pid — the only place the machine name existed — and binary to `git grep`. Removed, and `.gitignore` now has `*.sw?`.
- The username left the code and the docs (the `shell_quote` test, the `mc [user@host]` title test, four absolute paths), and the private sibling got its public name: `tortty-python`. `OUT` (442 KB of stray PostScript) untracked; `torbie.png` lost its C2PA block, 21 KB lighter.

## 2026-11-16 — CI watches the seam, and the actions are pinned
- A third CI job (`seam`) builds `tortty-core` for `x86_64-pc-windows-gnu` and `x86_64-apple-darwin`, which must pass, then asserts the **app** stops on the seam's own `compile_error!` and for no other reason — 35 and 4 errors before the seam, 1 and 1 after.
- `tools/platform-gate.sh` gained the second half: it also fails on `cfg(target_os|target_family|target_arch)` outside the seam, because that compiles everywhere and no cross-target build reports it. It bit at once — `clip.rs` branched on `cfg(target_os = "linux")` for the X11 PRIMARY, now `platform::has_primary`/`primary_get`/`primary_set`.
- Every action is pinned by commit SHA (`checkout`, `rust-cache`, `upload/download-artifact`, `action-gh-release`), `dtolnay/rust-toolchain` was replaced by plain `rustup`, and `ci.yml` got `permissions: contents: read`.

## 2026-11-15 — the restored screen keeps its clusters (1.0.96)
- `restore_state content` brought `emoji-check.txt` back with the picture from before `B66`. `B67` confirmed and closed the same session.
- Cause: `snapshot()` writes one character per cell (`out.push(c.ch)`) and the `Row.tail` that carries the cluster's codepoints never reached the bytes. Measured: `👨‍👩‍👧` is a 2-column cell with a tail of 4 and its snapshot was the three bytes of `👨`; `🇧🇷` → `🇧`; `👍🏽` → `👍`; `❤️` → `❤`.
- Fix: `snapshot()` writes `row.tail_at(x)` after the base character, the order the bytes arrived in; `a_cluster_survives_the_snapshot` covers the five shapes.
- Verified on the release build: `session-0-0.ans` carries `1f468 200d 1f469 200d 1f467`, `1f1e7 1f1f7`, `1f44d 1f3fd`, `2764 fe0f`, and the restored line is pixel-identical.

## 2026-11-15 — a resize carries the cluster (`B68`, 1.0.97)
- The report was "the flag did not come back": a snapshot written **before** 1.0.96 cannot invent the second indicator, but a resize of the same session broke it too — that one is ours.
- Measured on 1.0.96: `cat emoji-check.txt` at 101x34, a `resize` to 88x33, line became `BR 🇧   PT 🇵 ...`; snapshot had `0x1f1e7`, no `0x1f1f7`.
- Cause: `reflow()` flattens `row.cells` and rewraps; the `Row.tail` — codepoints addressed **by column** — was left behind. `B66` had declared that a limit; it was not.
- Fix: tails travel beside the cells, re-attached with `add_tail`; `a_resize_carries_the_cluster` walks 40 → 8 → 40 → 25 → 5 columns.

## 2026-11-15 — the defaults split by system
- One defaults file carried the chords of one system, and chords are not portable: `Ctrl+Shift+C` is not the mac gesture, `Alt+1` under Option types `¡`, `Win+1…0` launches the taskbar.  `Super` is *correct* on macOS (`super` = ⌘) and dead on Windows.
- Split into a common base (`crates/core/defaults/tortty.conf`, only chords correct, primary and collision-free on all three) plus `tortty-linux.conf`, `tortty-macos.conf` and `tortty-windows.conf`, parsed on top by `Config::base_for(os)`; `Os::current()` is a compile-time choice, so the binary carries one template and nothing is sniffed.
- macOS: `⌘C/V/T/W/N/Q`, `⌘1…0` for tabs; Windows: no `super` family, tabs on `Alt`. Three tests: every system reaches every action, no template repeats a base line, and the four files parse.

## 2026-11-15 — the Windows template measured in a guest
- The template rested on "the shell eats Win+1, Win+arrow and Win+letter": convention, not measurement, so it went to a Windows 10 21H2 guest (19044) driven headless — QEMU's `sendkey`/`screendump`, a WinForms probe logging a `WH_KEYBOARD_LL` hook and `WM_KEYDOWN`/`WM_SYSKEYDOWN`, an HTTP server at `10.0.2.2`. Font: the default became **`Consolas`** — 103 families listed, no Cascadia Mono, so the template named a family that could only fall back.
- Super: `Win+1`, `Win+↑`, `Win+Shift+S` and `Win+R` were seen by the hook and by **no window at all** — taskbar, snap, snipping overlay and Run dialog took them, as the template assumed. `Alt+1`, `Alt+↑`, `Alt+Shift+↑`, `Ctrl+Shift+1` and `Ctrl+Shift+T` came in as `WM_SYSKEYDOWN`/`WM_KEYDOWN` in the focused window.

## 2026-11-14 — `chafa` in the other two formats (`B3`, 1.0.86)
- Against 1.0.85: `chafa -f kitty` and `-f iterm` drew nothing while sixel worked — two defects.
- **Kitty**: `chafa` base64-encodes each chunk **on its own**, so padding sits mid-string and the strict decoder answered `EINVAL:base64` to every third chunk (137 refusals, zero images). Chunks are now decoded as they arrive, a padded one whole and an unpadded one handing its leftover on.
- **iTerm2**: `chafa -f iterm` sends an **uncompressed TIFF** (`II*\0`, IFD at `0x1808`), not `imgcat`'s PNG; new `crates/core/src/tiff.rs` reads strips, 8 bits per sample, either order, and feeds the `f=32` path. A compressed TIFF is refused.
- Verified on Xvfb with `brazil_flag.png`: both draw and the prompt lands under the picture.

## 2026-11-14 — the alternate screen keeps the history (`B63`, 1.0.87)
- After `mc` the scrolled-off history was gone: on 1.0.86, 40 lines in a 12-row grid leave `scrollback 29`; `mc` gives `0`, quitting `1`.
- Cause: `CSI ? 1049 h` arrived at `enter_alt()` as the *clear the history* flag: `1049` asks for the **alternate** screen to be cleared, not the main one's lines, and nothing refilled the hole: alt-screen scrolling already refuses the history (`keep = full && alt.is_none()`).
- Proof: core test `the_alternate_screen_keeps_the_history`; probe on Xvfb with `mc` (29 → 30 → 31, never 0) and `less` (32 in, 32 out).
- `enter_alt()` stopped clearing it; `ED 3` on the alt screen became a no-op for the history and the pictures under it.

## 2026-11-14 — the shortcuts are `map` lines in the defaults (`M-H`, 1.0.88)
- The chord table was the last family of defaults still hardcoded (`keymap::Bindings::base()`), duplicated as a comment in `DEFAULT_CONF` with nothing keeping the two in sync.
- The table now *is* the defaults text: 50 `map` lines in `DEFAULT_CONF`, an empty `Bindings` in the fallback, and `Bindings::base()` is gone.
- Deleting a default line frees the key, like `unmap`; test `the_default_table_keeps…` reads `Config::base().bindings`, so a dropped chord fails the suite.
- Probe (Xvfb): `Ctrl+Shift+T` opens a tab; `map ctrl+shift+t new_workspace` gives 2 workspaces and no tab; `unmap` makes the chord do nothing.

## 2026-11-14 — the defaults are a file (`1.0.90`)
- `DEFAULT_CONF` was a 131-line, 4 431-byte string literal inside `config.rs` — git saw configuration as code, `"pretty theme"` in the middle of the palette comment.
- It is now `crates/core/defaults/tortty.conf`, taken in with `include_str!`: one binary, no disk read at runtime, still "the parse of `DEFAULT_CONF`"; Cargo tracks the file, so an edit rebuilds.
- The defaults can be pointed at (`--config` is a factory reset) and copied, which nobody could do while they were a string.
- Proof: `Config::base()` dumped before and after is identical, line for line (626 lines of `Debug`, the 50 chords included).

## 2026-11-14 — a context menu per place (`B64`, 1.0.91)
- The sidebar's menu came out elsewhere: built from `cell_at`, which clamps to column 0, a click 164 px in put the grid's menu at the grid's left edge.
- The menu became one type with four lists (`GRID_MENU`, `CARD_MENU`, `TAB_MENU`, `BAR_MENU`) and two anchors: the cell on the grid, the pointer on the sidebar and the bar. `MenuState` carries list, anchor and subject.
- `Close tab`/`Close workspace` are dim on the last one (the window's close is a keyboard decision, `I20`), `Move up`/`Move down` at the ends; the grid's menu stays the child's when it asked for the mouse.
- Probe: card menu at the pointer, `Rename` named three workspaces, tab menu closed one.

## 2026-11-14 — the damage counters speak English (1.0.92)

- `Renderer::linhas_remontadas`/`celulas_remontadas` were the last Portuguese
  symbols in `render.rs`, against the convention; they are now `rows_built`/
  `cells_built`, which is also what the socket has been publishing (`"rows_built"`,
  `"cells_built"`) since the counters were added — the field and the JSON key now
  carry the same name.
- Probe (Xvfb, 40×12): the first frame built 12 rows and 480 cells (one screen,
  40 per row); after `seq 200` across 4 draws, 36 rows and 1440 cells, ratio
  exactly `cols` — the counter still counts what it counted.

## 2026-11-14 — a picture cannot claim cells the grid has not (1.0.93)
- Measuring `chafa`'s formats: `chafa --size 200x120 -f kitty` on a 60x45 grid left a placement of **200x100 cells at row -2** — rows that do not exist — and the prompt's first `EL` took the whole picture, because `ED`/`EL`/`ECH` erase a picture whole (`B3`) and the phantom rectangle covered every cell.
- `Graphics::place` now takes the grid and cuts `cols`/`rows` to it; `handle`, `sixel` and `FileRequest` carry the grid as `iterm` did. A placeholder (`U=1`) keeps its grid.
- Measured: the four formats are unchanged (59x30, 60x30, 60x30 cells; correlations 0.977 / 0.991 / 0.992); the oversized kitty placement is now 60x45 at row -2 and **survives** the prompt redraw.

## 2026-11-14 — an emoji sequence is one cell (1.0.94, `B66`)
- The cell held a `char` and the rest went to `marks`: `👨‍👩‍👧` took **six columns** and drew three faces, `👍🏽` four and a hand **and** a box, `🇧🇷` was `BR`.
- Core: `marks` became `tail` (`MAX_TAIL` 16) and `put_char` asks `try_cluster` first: a mark, joiner, selector, keycap or modifier joins the cell behind the cursor. `emoji_presentation` sets the width and `promote_wide` takes the column at right (`❤️` 2, `❤︎` 1).
- Drawing: `shape::cluster_gid` gives the **one** glyph a face gives the cluster and `Fonts::cluster_bitmap` walks the chain; only plain marks paint over the base.
- Measured on 1.0.94: composed family, real flags, five tints, keycaps, `VS15`/`VS16` differing; parser 39.8 → 40.1 MB/s.

## 2026-11-14 — emoji and images were one gamma dark (1.0.95)
- Reported as "os emojis parecem escuros": the font's heart is `(244, 67, 54)` and the screen showed `(231, 14, 9)` — that colour through sRGB → linear with no encode back; the banana `(255, 228, 180)` came out `(255, 197, 115)`.
- Cause: `render.rs` picks a **non-srgb** target on purpose (cell colours are sRGB, not to be linearized again), while the emoji atlas and image textures are `Rgba8UnormSrgb`, so sampling decoded them and nothing encoded them back; a solid `(128, 128, 128)` was drawn `(55, 55, 55)`.
- Fix: `image.wgsl` gained `encode_srgb`, and `fs_img` returns the encoded colour; textures stay sRGB, so minification still filters in linear space.

## 2026-11-13 — a flow selection starts at the anchor

The owner pressed at line 20, column 30, dragged to a lower line at column 5: the copy was right, but the highlight on line 20 walked from column 30 towards column 5. `Span::visible` took the start column as `min(a.col, b.col)` — the rule of a **block**, dragged from any corner, not of a flow, whose first row starts at the anchor. `span_text` reads the two anchors directly, so only the paint was wrong. The block keeps the low/high pair now, and the flow takes `a.col` on its first row and `b.col` on its last. Verified by `a_flow_selection_dragged_backwards_still_starts_at_the_anchor` and an Xvfb probe of the report: columns 5/10/29 stay `000000`, 30 onwards takes the selection colour.

## 2026-11-13 — the chrome is one scene (`M-Q`)

Bar, cards and toast were written twice — the drawing in `render.rs`, the click test in `app.rs`, the same coordinates in two formulas — and three bugs in one session came from that. `chrome.rs` owns the geometry now: `Metrics` (cell, padding, bar, sidebar, grid), `Layout::build` (one slot per tab, the whole cards that fit) and one hit test that converts window px to origin space once. The label text and width, the bell included, come from there; `tab_at` and `card_at` became three-line readers. Five tests and an Xvfb probe: a click 16 cells in lands on tab 2, card 2 selects workspace 2.

## 2026-11-13 — `OSC 133`, the shell says where the prompt is (`M-R`)
- The core kept nothing of `133;A/B/C/D`, so the scrollback was a wall: no prompt to jump to, no range, no status. `crates/core/src/prompt.rs` holds the marks — `PromptStart`, `CommandStart`, `OutputStart`, `CommandEnd` with the exit status — on **absolute** lines, capped at 512, pruned when the history ceiling eats it.
- `Ctrl+Shift+Up/Down` walks them: the prompt lands on the first row, and at the ends the key does nothing . The socket's `state` reports the last eight.
- Verified: five `prompt` tests, four `Term` tests (letters, status, unknown letter, `RIS`) and an Xvfb probe: four prompts at lines 6/11/16/21, `pin` 0 → 6 → 11 up and 11 → 6 → 0 down.

## 2026-11-13 — `OSC 7501`, the program says what it is doing (`B47`)

The catch-all `_ => {}` threw away the one thing a terminal cannot infer: `terraform` is *blocked on a permission*, not "something happened". `status.rs` implements the spec's v0.4 with its own hard caps. Records live on `Term`: one per `id` path, replaced whole by each report, `app` inherited from the nearest ancestor, `clear` taking the subtree, 256 of them with the least recently updated evicted. The presentation reuses what exists: the root record drives the tab's progress bar (`working` 1, `blocked` 4, `error` 2), `OSC 9;4` feeds the root until a real report arrives, and `done`/`blocked`/`error` raise the badge, card or toast; `OSC 133;A` and exit drop `working` and `blocked`, never `done`.

## 2026-11-13 — shortcuts are a table, remappable from the config (`M-H`)
- `crates/core/src/keymap.rs`: `Chord` (key + modifiers), `Action` (nineteen, two taking a number) and `Bindings`, with `map CHORD ACTION [N]`/`unmap CHORD` in the config's syntax; defaults in `Bindings::base()`.
- `App::press_local_keys` lost the four hand-matched blocks (`shortcut_ws`, `alt_digit_only`, the `ctrl+shift+c/v` pair, the paging `match`) for one lookup: a bound chord becomes `run_action`, an unbound one reaches the program. A digit under `Ctrl`/`Alt`/`Super` comes from the **physical** key, so `Ctrl+Shift+2` still means 2 on ABNT2.
- Verified on Xvfb: `ctrl+shift+t` opens a tab; `map ctrl+shift+y new_tab` opens one on the new chord and `unmap ctrl+shift+t` stops the old; two bad `map` lines give two config errors with the rest of the file holding.

## 2026-11-13 — search the scrollback (`M-D`)

`find(term, query)` walks the history and the grid once, in absolute lines, and returns `Hit { line, col, len }`; `step` wraps at both ends. Folding is ASCII only, documented: a full Unicode fold would change how many cells a match covers. The app got a modal bar (`Ctrl+Shift+F`): the keyboard belongs to the query, `Backspace` on an empty query closes it, `Enter`/`Shift+Enter` walk, `Esc` closes, and the view goes to the match's line on the first grid row. The renderer builds a per-cell mark mask with the frame, so a match overrides the cell's own colour — dim amber `#4a3d00`, current `#d7a500`. Typing `needle` over 40 lines gave 6 hits and `view_off` 37.

## 2026-11-13 — images gain a placement id and a depth (`M-L`)

`Placement` gained an `id` (`p=`) and a depth (`z=`). An id unique per image **moves** that placement instead of adding another, and the delete set follows the spec: `d=i` the image, `d=p` one placement, `d=P` every placement. Depth is one buffer in two spans: placements with `z < 0` sort first and are drawn **before** the grid, so a picture sits behind the text. A `graphics` test covers it (`p=3` twice moves, `p=4` adds, `d=p`/`d=P` keep it), and on Xvfb a red 2-cell image over "AB": `z=1` shows 361 red px and no glyph, `z=-1` 279 red px and 17 glyph px. The Unicode placeholder (`U=1`) and `M-L` stay in the queue.

## 2026-11-13 — the search bar became two chips (`M-D`, visual)

- The first bar was one translucent strip with `find: query  1/3` inside: it read as part of the grid and the count vanished into the same text.
  Now it is `[find: query_ ]` and `[ 1/3 ]` — the brackets are the text, as the owner sketched, so the shape holds at any cell width, each chip as wide as its text.
- The surface is the grid's background mixed 14 % towards the text colour, opaque with a 1 px edge: nothing shows through. `[ no match ]` is red; no chip while the query is empty; the cursor is amber. A query longer than the room keeps its tail.

## 2026-11-13 — the search query takes spaces (`M-D`)

- The space bar arrives as a named key, never as text, so the bar's catch-all
  swallowed it: `error: ` and `foo bar` could not be typed at all. In the bar a
  space is now a character like any other; a chord that starts with Ctrl/Alt/Super
  still goes to the child.
- `find` now stops at the last non-blank cell of a line. The comment already said
  trailing blanks are not text, but nothing implemented it, so a bare space
  matched the padding to the right of every line — 94 hits where 4 lines had it.
  A space now finds the gaps inside a line, and no match starts in padding.

## 2026-11-13 — an image animates, and the core keeps no clock (`B2`)

The core animates an image it cannot see. `a=f` describes a rectangle — where it goes, blend mode, canvas colour, the two frames, its gap — and `a=a` the controls: stop, run, load, jump, gap, loop. The core stores recipes: composing is pixel work and the PNG decoder lives in the app, so `Graphics::advance` takes the app's clock and `gap_ms` is what it schedules. The app composes (`compose`/`paint`/`blit`, `Y=` colour, `X=1` replace or source-over), caches textures by `(version, frame)` and wakes once per frame in `about_to_wait`, only for the visible tab. On Xvfb, 150 ms red/green/blue frames came back `ff0000`, `00ff00`, `0000ff`; `s=1` froze one, and `a=c`/`r=1` answer with a reason.

## 2026-11-13 — the grid's context menu (`M-V`)

Right button offers Copy, Paste, Open link, New tab. `chrome::Menu` hangs the box from the pointer's cell and flips it up when the bottom would cut it; the same numbers draw and hit-test. What is usable is decided when the menu opens: Copy needs a selection, Open link an `OSC 8` target under the pointer. Arrows walk the rows, Enter runs one, Escape and any other key close it: a menu that swallows the keyboard would be a dialog. A child asking for the mouse keeps the right button; Shift asks for the menu. On Xvfb the box opens at 106x75 px, its 4th row opened a tab, and Escape put back the same pixels.

## 2026-11-13 — Unicode placeholders and combining marks (`M-L`, `M-U`)

A zero-width character no longer takes a cell: it lands on the character before the cursor, up to three per cell, and is drawn over it at the font's bearing. The marks live beside the cells (`Row::marks`), so the scrollback does not pay for a feature almost no row uses; writing a character clears them, in the slow path and in the ASCII run fast path. With that substrate `U+10EEEE` cells work: `a=p,U=1` creates a **virtual** placement, the cell's foreground carries the image id, its underline the placement id, the diacritics the row and column. A 2x2 image over four placeholders came out red, green, blue and yellow.

## 2026-11-13 — Sixel (`B3`)

`ESC P ... q ... ST` now becomes a picture. `sixel.rs` is pure arithmetic — palette, `!n` runs, `$`, `-`, both colour spaces — so it has no dependency, no clock and no allocation beyond the raster: `size` walks the stream for the geometry and `decode` paints once. The body is kept and decoded in the app like a PNG, through `decode_pixels` with the theme's background for the opaque case. `DA1` gained the `4`, or a producer would never send sixel at all. Bounds: the body shares the image cap, a raster above 8.5 M px is refused, and the oldest picture goes once there are more than 64. On Xvfb a 40×36 red picture landed at 1596 px.

## 2026-11-13 — Sixel leaves the cursor under the picture (`B3`)

`chafa -f sixel` drew the picture and the prompt never appeared: the image started on the prompt line and ran past the bottom of the window. The VT340 leaves the cursor in place after a sixel and `chafa` sends no newline, so "in place" means the shell prints over the picture. The cursor now ends below it (`Output.lines` + `move_cursor`, the path the kitty `C=1` already used), so the content scrolls up when the room is not there, and `Graphics::scroll` moves the placement with the cursor. On Xvfb, a picture ending past the bottom of a 10-row window leaves `PROMPT-BELOW` on the row below it.

## 2026-11-13 — a picture lives in its cells (`B3`)

`chafa` drew the flag, then `mc` opened and the flag stayed in every cell `mc` left blank — `mc` does not take the alternate screen, it only clears what it paints. `ED`/`EL`/`ECH` erased the cells and left the placements, so a `clear` after a picture also left it behind. `Graphics::erase()` now drops the placements that intersect the span, and a picture in the history is untouched, since the screen was erased. The alternate screen keeps its own placements, because that erase would kill the main screen's pictures when `vim` clears the alternate one. On Xvfb: `clear` leaves zero placements, `mc` shows a clean screen, `less` hides the picture and gives it back.

## 2026-11-12 — kitty `t=s` resolves under `/dev/shm` (image ENOENT)
- `kitten icat` probes `d`/`t`/`s`, we answer `OK` to all three, and it picks shared memory: the payload is a NAME (`icat-XXX`), not a path, and opened as-is it resolved against the app cwd, so every shm transmission answered `Gi=0;ENOENT` at the prompt.
- The core resolves `t=s` to `/dev/shm/<name>`, a slash in the name is not a name and is refused (`EINVAL:shm name`), and `t=f`/`t=t` are untouched.
- The garbage (`^[_Gi=0;ENOENT^[[`) is zsh eating the reply as input (`ESC _` yanks the last argument).
- Verified: three graphics tests and an Xvfb probe — `icat brazil_flag.png` draws the flag (294381 px, 85% of the window), no reply on the grid.

## 2026-11-12 — `t=t` deletes only under the protocol's rule

- The payload path comes from the child (over `ssh`, from a remote) and `t=t` meant delete-after-read with no questions; per the spec, deletion now needs both a known temp dir (`temp_dir`/`TMPDIR`, `/tmp`, `/dev/shm`) and `tty-graphics-protocol` in the path — anything else is read but kept.
- Canonicalized before deciding, so `..` and symlinks cannot walk the check out of the temp dir, and decided after the read, on a path that exists.
- Verified with four app tests (deletes with the marker, keeps without it, keeps outside temp, keeps through `..`).

## 2026-11-12 — `?6` (DECOM) offsets the absolute moves only
- `cursor_to` adds the region top for whoever asks, right for `CUP`/`HVP`/`VPA` and the `DECSTBM` home, but the relative and column moves passed `self.cy`, already absolute: with `?6h` and a region, `CUU 1` walked two rows **down** and `CHA 5` changed the row.
- Split by kind, per `xterm/cursor.c`: `CursorUp`/`CursorDown` stop at the margin but only from inside, and the column moves pass the row through `CursorRow`, which undoes the offset before `CursorSet` restores it; `?6` also homes on the flip.
- Verified with two tests, the absolute moves with the offset and the relative without, both with the conditional margin rule; `tortty-java` `B39` keeps the conditional clamp and homes nothing on the flip.

## 2026-11-12 — `a=q` loads the file before saying OK

The spec says a query "will try to load the image and respond with either OK or an error", but `graphics.rs` resolved `t=f`/`t=t`/`t=s` only for `a=t`/`a=T`: a query carrying a name fell through to the capability probe — `OK` for a file never opened, the name neither read nor removed, which is how `kitten icat` probes before transmitting. `q` now goes through the file branch, and `provide` answers the verdict instead of storing: `OK`, `ENOENT`, or `EINVAL:unsupported transmission` when the bytes are not the size `s=`/`v=`/`f=` claim. End to end: the marked temp file is read and deleted, the unmarked one kept, a missing one answers `ENOENT`; on `1.0.63` the probe left **both** files.

## 2026-11-12 — a notification out of sight keeps its text (`B8` a+b)

A command in tab 2 while reading tab 1 left a badge and no way to read it: `pump` toasted only the front tab, and entering a workspace acknowledged every tab. The toast now follows visibility, not arrival: `visit_active` shows what is pending when the tab reaches the front, and acknowledges it then. Card and label are two signals now: a notification out of sight raises its workspace's **card**, and entering clears only that, leaving each badge for its visit. With the new `tabs_alert`/`cards_alert` fields: arriving out of sight leaves `[false, true]` and no toast, re-entering gives `cards_alert=[false, false]` with the badge on, and the visit toasts `chegou`; `1.0.66` is **null**.

## 2026-11-12 — `OSC 9;4` progress on the tab and the card

The progress form was **swallowed** on purpose, since a 1 Hz keepalive would pin a toast; the cost was a class of programs reporting nothing. `Term.progress` is `(state, pct)` now — `0` and `RIS` clear it, an unknown digit state stays swallowed — and the parser gained no branch. The bar is **2 px on the bottom edge** of the tab label and of the workspace card, in the toast's three shades, the indeterminate one a still band at 35%; on an alert tab it takes the label's text colour. On Xvfb at 60x9: 37% green up to `x=131` of a 96 px label, error `cd0000`, indeterminate `8bd3d3`.

## 2026-11-12 — iTerm2's inline image (`B3`, the cheap half)

`imgcat` drew nothing: the escape fell into the catch-all. The payload is base64 → the **same** `transmit`/`place` the kitty path uses, with `a=T`, `C=1` and the cursor cell as the anchor, so the image scrolls and is pruned with the history. `width`/`height` are read in the protocol's four forms: bare cells, `px`, `%` of the grid, `auto`. One OSC form carries megabytes, so the 4 KiB cap is 16 MiB **only** when the body is known to be `1337;File=`, decided at the tenth byte. `inline=0`, the protocol's default, asks the terminal to write the child's bytes to disk; `Output.refused` carries the reason and the app toasts the refusal. A 40x38 red PNG changed 11704 pixels.

## 2026-11-12 — `B55`, the walk goes both ways

- The row above the cards walks the list **up** as the last row walks it down —
  symmetric, same 500 ms cadence (crossing rows keeps the timer
  running: the reversal is not a full step's wait).
- Both rows exist only while there is more list on that side; with the offset at
  the top the first row still drops on the first card, and vice versa.
- Measured on Xvfb, 8 workspaces in 6 rows: down `0→6` in 3.0 s, up `6→0` in
  2.5 s, gaps 0.46–0.51 s, order untouched (`ws` 0); the drop after the walk
  lands the workspace at 7, and the row over card 1 still lands at 1.

## 2026-11-12 — `B55`, the strip below the cards is not a card

The walk was tied to the column's last text row, which is **on** the last card: a drag one millimetre past that card turned the walk on with the hand still over a card, so instead of dropping there the list rode to the end at 500 ms a card — five cards in 2.5 s, measured. The column draws **whole cards only** now and leaves its last row free: the strip is a place of its own, `card_at` never names a card there, and only the strip walks. On Xvfb with 19 workspaces and 34 rows, a drag into the strip walked `off` 0→6 and stopped at the end.

## 2026-11-12 — `B61`, the geometry is the window's, not the lock's

One line tied two questions: `remember_geom = self.owner.is_some()`. Who may restore and write the session is one decision — two windows saving one tab list erase each other's work — and the size and place a window opens at is another, which every window has; so a second instance, unable to take the `flock`, came up at the 980x640 default. Geometry is now read whenever the command line did not ask for a grid, and the layout is restored only by the owner; `save_geometry` still returns early for a window that owns nothing, so the second one reads and never writes. With `window.json` at 700x500 on Xvfb, both windows open 700x500 (`1.0.68`: 980x640).

## 2026-11-12 — `B62`, the workspace list closes around the hole

- `Super+Q` on the workspace in front promoted `parked.remove(0)` and set
  `ws_idx = 0`, so closing the 9th of 19 put you on the **1st**. The tabs never did (`close_tab_at`: `active.min(len - 1)`), nor should the list.
- The rule is one named function, `successor_slot(ws_idx, parked)`: the
  logical order is `parked[0..ws_idx]`, the front, `parked[ws_idx..]`, so the successor is `parked[ws_idx]`, the predecessor `parked[ws_idx - 1]`. `None` means "the app closes".
- Measured on Xvfb, 19 workspaces each with its `OSC 0` title: select `ws9`, `Super+Q` → **`ws10` selected as the new 9** (before:
  `ws=0`); walk to the end (`ws19`), `Super+Q` → **`ws18` selected** (before:
  `ws=0` again). New `--selftest` case `workspace_close_keeps_the_place`, five positions.

## 2026-11-12 — the image source crop (`x`/`y`/`w`/`h`)

- The renderer already sampled with a `uv` rectangle, hardcoded to `[0,0,1,1]`: the crop is that rectangle as a fraction of the picture, so the feature is four keys plus `Placement::uv(source)`, testable in the core.
- The cells follow the crop when `c`/`r` are absent (a 20x20 crop of a 40x20 image is 3 cells), and a rectangle leaving the picture is refused with `EINVAL:crop outside the image` — clamping would hide the caller's mistake; the bytes stay stored.
- Measured on Xvfb, 40x20 PNG, red left, blue right: whole
  picture → `ff0000` at the left, `0000ff` at the right; `x=20,w=20` → `0000ff`
  across the whole 3-cell box; `x=30,w=20` → no placement at all. Two core tests.

## 2026-11-12 — `bold_as_bright`, and the three siblings agree

`SGR 1` over `color0..7` drawing the bright variant (`8..15`) is xterm's `boldColors`. The key existed only in `tortty-python`: Rust and Java refused it as unknown, so a shared config lost a line on each. The rule is one core function, `color::bright`, tested on the ends — `Idx(0..7)` gains eight, everything else is itself — defaulting **off** as in Python: the palette is the owner's. The renderer applies it to a bold cell's glyph colour and skips reverse video. On Xvfb, `off` shows only `cd0000` for bold and plain; `on` shows `ff0000` for the bold half. `CONFIG.md` gained the key; `SIBLINGS.md` moved it out of the Python-only column — 32 keys in all three, 8 divergences.

## 2026-11-12 — the bell replaces the painted label (`B8c`)

The badge was the whole label painted yellow (`Idx(3)`), louder than the news and at the cost of the tab's colours. The **bell** `U+1F514` sits in front of the label in two reserved cells, and the label keeps its background. The bell comes from the RGBA atlas when the font has a colour emoji, from the mask atlas tinted with the label colour when it does not. One code path, because the sink decides: the chrome's colour glyphs travel in their own span, drawn **after** the chrome. `OSC 9` from the tab in the back, on Xvfb: `1.0.69` painted the whole ` 2 two ` label `cdcd00`; now it stays dark under a gold bell.

## 2026-11-12 — the toast gets its corner, and a shadow (`B57`)

The box was a hard rectangle and the pipeline paints through one texture sample (`color.a * atlas.r`), so a corner could not come from geometry. No second pipeline: **one** anti-aliased quarter disc (8×8, 4×4 samples) baked into the mask atlas, sampled by a nine-patch with `u`/`v` mirrored — one tile rounds every corner, the atlas never grows. The border became the ring between two rounded rects; the shadow two veils, the lighter further out — nested rects cannot be soft, so softness is the sum of two edges. Measured on Xvfb, accent pixels at the bounds: `1.0.69` showed `cdcd00` at all four corners; now `000000` at three and `b3b300` six in, the arc.

## 2026-11-12 — the drag auto-scrolls the workspace column (`B55`)

Workspaces are reordered by dragging a card onto another card, so a card outside the window has nothing to aim at: in `1.0.65` the card moved one slot and stopped. Holding the drag on the column's last text row now scrolls the list by itself — one card per `CARD_WALK` (500 ms) — while the drop position stays the card under the pointer, so the order changes only at the drop; the wheel backs up mid-drag.

Measured on Xvfb, eight workspaces in six rows: `cards_off` used to stick at 1 with `ws` 0→2; now it walks 0→2→4→6 with `ws` on 0, and dropping on the card now in view lands the workspace at the end.

## 2026-11-11 — `pi` image detection is upstream (`B52`)

- `pi` drew no image inside tortty because `pi-tui` picks the image protocol only by terminal name (`TERM_PROGRAM`, `KITTY_WINDOW_ID`, …) and `tortty` is not in the list (`detectCapabilities()` answers `images: null, hyperlinks: false`); our half already worked — the `f=100` path draws and `a=q` is answered.
- Verified end to end with `PI_IMAGE_PROTOCOL=kitty` (`PI_HYPERLINKS=1`): the owner read `brazil_flag.png` in `pi` and the picture drew on screen.
- Closed as an `EXTERNALS.md` row (proof + workaround) plus one line in `FEATURES.md`, no code of ours; if upstream lists the name, the row leaves.

## 2026-11-11 — the keyboard walks and moves workspaces (`B49`)

- `Super+Up/Down` selects the previous/next workspace and `Super+Shift+Up/Down` moves the front one a place up/down the sidebar, using the same `reorder` as the card drag so the front follows itself; walk and carry both clamp at the ends.
- Both live in `shortcut_ws`, before the encoder, so the child never sees the keys — the same stance as `Super+N/Q`, which the WM may also swallow.
- Verified with `a_workspace_walk_clamps_at_both_ends`, the carry riding on `move_workspace`, covered by the `reorder`/`moved_front` tests.

## 2026-11-11 — Alt+drag selects even with the mouse reported

- With `?1000/1002/1003` every drag went to the child, Alt included; now Alt+Left starts a local block selection (`select_input`, the `B5` Alt) and its release ends it, so Alt may go up mid-drag.
- The **press** decides the gesture and a press the child already holds is never stolen (`held`), and the motion only extends a selection `select_input` started (`dragging`).
- Verified with an Xvfb probe: a plain drag delivers `ESC[<0;3;1M ESC[<32;10;2M ESC[<0;10;2m` with `sel` null, while Alt+drag leaves the screen untouched and sets a block `sel` of `pha beta`/`lta epsi`.

## 2026-11-11 — `OSC 52` sets the clipboard (`M-R`, half)

- The parser takes `52;c;text` (CLIPBOARD) and `52;p;text` (PRIMARY); the app drains each tab after the feed, front and parked, and an empty body clears, as in xterm.
- Never the reverse: the `?` query is refused with no reply, and so are non-UTF-8, control characters and bodies cut at `MAX_OSC` (cut base64 still decodes); payloads ride the 4096-byte OSC cap (~3 KB decoded).
- Verified with seven `osc52_*` core tests plus an Xvfb probe where the child's escapes landed on the real selections (`CLIPBOARD: 'hello remote'`, `PRIMARY: 'prim'`, read back with python-xlib).

## 2026-11-10 — the toast says what it is about

The notice was one line cut at the grid width, pinned to the bottom-right corner, and two notices in a row overwrote each other. There are two levels now: a **title** in the foreground colour and a **detail** pulled 22% towards the surface, wrapped at the box margin and capped at four lines. Three shades come from the palette, and time follows the shade — 3 s receipt, 10 s warning or error, 8 s notification. No key takes it out and a **click** does. A different notice waits in the queue and equal words only raise the count (`×3`) without restarting the clock. Verified on Xvfb: a second notice changed **0 pixels**.

## 2026-11-10 — the font chain was one index short of the braille

`pi` draws its spinner with braille (`U+280B`) and the cell came out blank — no tofu, nothing, though the cell existed with width 1 and held the character: the font chain had never been asked. `FACE_FALLBACK = 3` sat beside `FACE_BOLD_ITALIC = 4`, so index 4 was two things: `face(4)` returned the bold-italic, the chain's DejaVu Sans — the only font here with braille — was never reached, and `glyph_bitmap` dropped the `gid == 0`. Styles now end at 3, the chain starts at 4, `is_from_fallback` is a plain comparison, and a compile-time `assert!` guards the numbering. Verified by `each_face_index_reaches_its_own_font` and `braille_comes_from_the_chain`, and on the binary: `⠋⠙⠹` leaves 76 lit pixels.

## 2026-11-10 — one fact in one place

- The same absence was told twice: `LIMITATIONS.md` carried the queued activities beside the accepted limits and `FEATURES.md` had a "Not implemented" line naming them again.
- Now `LIMITATIONS.md` keeps what is accepted, `BACKLOG.md` the queue and `FEATURES.md` what exists, with the id staying where it is the border of a real feature.
- Along the way: `B8` had six cells and `B55` no trigger, `M-N` was the named pipe piece of `M-X`, `M-Q`'s trigger pointed at itself through `M-V`, and `LIMITATIONS.md`'s header lost the `L<n>` id that nothing carries.

## 2026-11-09 — the reader stays on its text inside a `?2026` window (`B53`)

With `pi` writing, scrolling back made the text slide: every line the program wrote moved it one row, though the offset did not change. The owner's `--debug-log` measured it: 574 of 691 windows closed with the reader scrolled back (up to 78 rows), **none** moved the view, and 104 lines went into the history under it; the 53 that pushed lines carried `el` and no `ed2`/`ed3`/`home`. The `B41` rule caused it: any scroll inside a `?2026` window counted as redrawing, so `view_after_output` computed no output. `SyncTrace::repaints` now asks the content: `ED 2`, `ED 3`, cursor home or `RIS` mean the screen is being drawn again, and only those scrolls are ignored.

## 2026-11-09 — a workspace card is dragged to its place (`B49`)

The order of the workspaces was the order of creation: clicking a card changed which one was in front, never where it sat, and since the layout is saved as a list the wrong order came back on the next open. The gesture is the tab bar's: press, 3 px of travel before anything moves, and the card under the pointer is the place the dragged one takes, so the list moves as the hand passes. The front is a storage detail, not a place in the order: the list is gathered, moved as one vector and scattered back. Dragging the first of `/tmp/wsa,/tmp/wsb,/tmp/wsc` onto the last saved `wsa, wsc, wsb`.

## 2026-11-09 — a new workspace leaves the others (`B54`)
- `Super+N` looked like it shuffled the workspaces, and it did: the workspace being left was pushed to the **end** of the parked list instead of the place it occupied, so every workspace after it walked one step left.
- Measured on `1.0.53`: `/tmp`, `/var`, `/usr`, the middle one in front, then a new workspace saved `/tmp, /usr, /var, /var`; after the fix, `/tmp, /var, /usr, /var`.
- The fix is `park_front`: the front goes back into `parked` at `ws_idx`  and returns the new front's index — the last one, since the new workspace is appended. A free function tested over names (`0,1,2` with `1` in front): the trap is the arithmetic.

## 2026-11-09 — the block selection (`B5`)

`ls -l` and a log table keep their columns in the middle of the line, and a drag between two anchors takes every character between them: **Alt+drag** is the rectangle now. The shape travels in `Span` (`Shape::Flow` | `Shape::Block`): the block keeps the two corners' columns unsorted and sorts only the lines, `visible` returns a `Rect` with the flag, and `is_swap` cuts a block by columns on every row where a flow cuts only its first and last. `span_text` has a block half — the same column range per row, no soft-wrap joining, trailing blanks dropped. On Xvfb, the same drag over three rows of `aaa bbb ccc` gave `"eee\nhhh\nkkk"` with Alt and the full rows without it.

## 2026-11-09 — the layout is taken before the farewell (`B51`)

With `restore_state = content` the content came back and every tab in the wrong directory: `cd /tmp` plus `quit` wrote `{"cwds":[null]}` with `content` and `{"cwds":["/tmp"]}` with `layout`. The farewell hangs every pty up **before** `save_geometry`, and a tab's directory is `/proc/<pid>/cwd`: by the time the layout was written the children were gone, `prefer_cwd` got `None`, and `null` is as legitimate as a real path, so nothing complained. Only `content` suffered: `last_words` does not run when nothing is written. `exiting` reads the layout first now, and `save_geometry` requires it, so the order is the compiler's business. A test with a real pty pins it: `/proc` answers while the child lives, not after `hangup`.

## 2026-11-09 — a file dropped on the window (`B50`)

Dragging a file from the file manager onto the terminal did nothing; now the **path** goes into the child, quoted for the shell and written like a paste, bracketed when the child asked for `?2004`. Nothing else: no new tab, no `cd`, since the terminal does not know what runs there. `shell_quoted` sends a path the shell does not touch as it is, and wraps anything else in single quotes with the embedded `'` closed and escaped. `WindowEvent::DroppedFile` feeds `drop_path`, and the socket grew a `drop` verb for the same path, so it is verifiable without a drag source. The winit arm itself has no test: Xvfb has no drag source.

## 2026-11-09 — the marker is decoration, not content (`B48`)

`── content restored from the previous run ──` is fed into the grid so the owner sees where the past ends, and the snapshot carried it: every restart saved the previous marker, so a tab reopened five times came back with five markers and no content. `Row` gained `chrome` — a row the terminal itself wrote about the session, skipped by `snapshot`. `Term::feed_chrome` sets the mark while a feed runs, in `put_ascii_run` as well, since the fast path never passes through `put_char`. The mark belongs to the **row**, not to a position: it survives the scrollback and the reflow. Three real restarts: `content restored` counted **0** every time.

## 2026-11-09 — one owner of the state (`B46`)

Two windows on the same `window.json` restored the same tabs and the last to close decided the next run — the open session lost its layout. `state::lock` takes a **non-blocking `flock`** on `state.lock` beside the state file and returns an `Owner`: the owner is asked of the kernel. The owner restores layout and content and is the **only** writer; a window that finds it taken is **scratch** — one tab in the directory it was called from, 980×640, no restore. `restore_state = none`, `--cmd` and `--cols` do not even try the lock. With two instances on one state dir: the owner came back 72×26 with both workspaces, the scratch 101×34 with one.

## 2026-11-09 — the child's last words are in the snapshot

`restore_state = content` kept the screen but never the last line a program writes on the way out, and the cause was the **order** inside `exiting`: `save_geometry` ran before the child had been told anything — not "sometimes", always. `Pty::hangup` sends `SIGHUP` and returns without waiting, a bare `kill(2)`, since `portable-pty`'s `kill` waits 200 ms per child. `App::last_words` now runs first when the window closes: hang up every pty, feed the readers for up to 250 ms or until every child is gone, then write the snapshots — and nothing under `--cmd`. Against `1.0.46`, a child trapping `HUP` is present in the new snapshot and absent from the old one.

## 2026-11-09 — `B45`: `restore_state`, and what comes back

`M-I` gave back the arrangement and nothing else — same tabs, same directories, empty screens — which is one of three reasonable answers, so it became a config key with a ladder: `none`, `layout` (the default) and `content`. The snapshot is **ANSI**, written by `tortty_core::snapshot`: text, SGR and `OSC 8` links of the primary screen, alt screen dropped. Soft-wrapped rows come back without a hard newline, so reopening at another width reflows by the code that reflows a live resize. Each tab's snapshot is its own file, tmp plus rename, so a failed one cannot take the geometry with it. Five core tests: `content` reopens every tab's previous screen, `layout` opens them empty.

## 2026-11-08 — `M-P`: the reflow carries the selection

- `resize` bumped `abs_gen` and every anchor died, so a resize in the middle of a copy lost the selection — the Python's behaviour, and what `M-P` was about.
- `Term::resize_keep` takes the span by parameter (the core keeps no selection) and returns it remapped: the reflow records `(paragraph, cell offset)` of the points before the rewrap and `(row, col)` after it, the arithmetic the cursor already did; a row the ceiling ate returns `None`, and `apply_size` passes `tab.sel`.
- Verified with three new `term.rs` tests (carried, spans a wrap, dies at the ceiling) and `quality-check.sh --fast` green.

## 2026-11-08 — `DECKPAM`/`DECKPNM`: the keypad application mode

The parser took `ESC =`/`ESC >` and threw them away, so a keypad key always sent `7` or `+` and a program could not tell `KP_7` from the digit. `Term::keypad_app` is that mode now — cleared by `DECSTR`/`RIS`, answered by `DECRQM` as 66 — and `keys::encode` sent the VT100 table for a keypad key. A same-day correction: the table fired for any keypad key and the programs asking for the mode cannot read it — `xterm-256color` declares no `k0`..`k9`, so `zsh` beeped and `vim` read the sequence as `7`. Measuring the system terminal under `DECKPAM` settled it: NumLock off gives `^[OH`, on gives `7`. The table went out; the keypad sends the digit or the navigation key.

## 2026-11-08 — `B42`: the workspace list scrolls

The cards were drawn from the top at a fixed 2.4 rows and nothing moved them: a workspace past the bottom was reachable only by `Ctrl+Shift+1..9`. `App::card_off` is the first card drawn; the wheel walks it with the same hatch as the bar and the history — a detent is one card, a touchpad fraction accumulates in `card_frac` — and `card_at` adds the offset, so a click lands on the card the eye sees. `sidebar` cuts the list where the grid ends and `clamp_cards` keeps the offset inside it; no track is drawn. Eight workspaces in a five-row window: six wheel-downs hold at 6, and `Ctrl+Shift+1` returns to 0.

## 2026-11-08 — the layout survives the window (`M-I`)

Closing the window cost the layout: every run started with one tab. `state::State` now carries a `layout` — one entry per workspace with its name and each tab's cwd — and an old file still opens, with one tab. `session_layout` writes it on exit and `restore_layout` rebuilds it before the first frame: a directory that is gone falls back to the shell's default, and empty workspaces or out-of-range indices in a hand-edited file are dropped. `--cmd` and `--cols/--rows` do not restore, because a probe wants a clean terminal. Verified by `the_layout_survives_a_round_trip_and_loses_only_what_it_cannot_open` and three probes: two workspaces of two tabs return with `ws=1`, `/nao/existe` opens both, and the tab starts in the saved `/tmp/mi-cwd`.

## 2026-11-08 — `B43`: the card says what is in it

Every card said `workspace {n}` over `{title} ({k} tabs)`: the first row repeated the word the column already is, and the tab count answered a question nobody asks — what decides a visit is which program is there. The card is `N <name>` over the selected tab's title now, and `N <title>` alone when the workspace was never renamed, so the second row stays empty and `B42`'s arithmetic did not move. `ws_name` is born **empty**, and empty means never renamed: `finish_rename` accepts it, clearing the field goes back to the automatic title, and `restore_layout` drops the `workspace {n}` of older runs. Verified by `the_card_never_stands_on_the_number_alone`.

## 2026-11-08 — `I8`: the rename answers while the child holds the mouse

- `mc` enables `?1002` and the press on chrome had two implementations: the one used with the mouse reported only switched workspace and tab, so the double click that starts the rename (`I8`) and the drag that reorders tabs (`I10`) did not exist inside `mc`.
- `press_card`/`press_tab` are the one copy now, called by both paths: the sidebar and the bar answer first, with or without the mouse reported.
- Verified with an Xvfb probe with `mc` in front (`mouse_mode` 2): the same double click on the front workspace's card names it, where before the typing went to `mc` and the card kept `workspace 1`.

## 2026-11-08 — a restored session keeps its workspace numbers

Workspaces are stored with the front last, and the rebuild left `ws_idx` pointing there, so a session saved with the front first came back with it last and everything shifted left: `Ctrl+Shift+1..9`, the cards and the `dump` header pointed at the wrong workspace. `restore_order(total, ws)` now returns the build order (the others in file order, the front last) together with the number the front keeps, and `restore_layout` writes it back to `ws_idx` after the rebuild. Verified: `a_restored_session_keeps_the_order_of_the_file` reads `0, 1, 2` from the card mapping for every position, and on Xvfb three workspaces with `MID` in front reopened as `ws: 1`, `['', 'MID', '']` — the old code gave `ws: 2`, `['', '', 'MID']`.

## 2026-11-07 — `M-K`: OSC 9/777 notification with tab badge and card alert

The bell could flash but carried no text: `Term` now counts `notifs` and keeps `notif_text`, capped at 512, with `OSC 9` taking the whole payload and `OSC 777` only `notify`. One `pump` mirrors the drain — the foreground tab toasts, every tab fires window urgency — and `ring()` is gone. Two watermarks, because delivery is not acknowledgement: the drain advances `notifs_seen` exactly once, while the badge lives on `notifs_acked`, in the tab label while in front, the sidebar card while parked. Keys are ignored for 3 s (`NOTIF_FLOOR`), then the first delivered key or the visit acknowledges. On Xvfb: foreground toast 1724 px, a background tab 1824 px on the bar.

## 2026-11-07 — `B1`: kitty image by file, temp file and shared memory

`icat --transfer-mode=file` stopped at the capability query, because answering `t=f` with `EINVAL` made it report "terminal does not support the graphics protocol"; now that payload is read as a path and the protocol answers `OK` for all three media. The core still does no I/O: `Graphics::handle` returns a `FileRequest`, `Term` queues it, the app draining it with `serve_images` before collecting `child_out`, so the reply rides the same frame. `Graphics::provide` sends the bytes through the direct path, capped at 64 MiB; `Graphics::missing` answers `ENOENT`. On Xvfb with a 40×38 red PNG: `t=f` draws and `t=t` deletes the file.

## 2026-11-07 — the toast becomes a box (`B8`)

The toast was a strip across the last row with inverted colours, which erased the line and read as part of it. A box cannot use the theme's background as its own surface, since a black rectangle on black shows only the border, so the surface is the background veiled 14% towards the foreground — honest in a light theme too. Two rects, because the text would show through the veil. 1.5-cell gutter on each side of the text, 8 px above and below, one cell from the grid's right edge: the box spans two rows and a long text grows left. Measured on a 90×12 Xvfb: box 438 × 38 px, surface `#1e1e1e`, border `#cdcd00`.

## 2026-11-07 — `B40`: the wheel to a reporting child carries the finger's travel

The branch of `on_wheel` that hands the wheel to a child reporting mouse used the delta only as a **sign and a non-zero test**, so every `MouseWheel` became one whole notch — and a touchpad sends fractions at up to ~125 events/s, so a whisper of the finger was worth dozens of notches. Two more things in the same path: the SGR wheel **release** went out, which no xterm sends and which a TUI counting reports rolls twice. `mouse::child_notches` accumulates the travel in a per-tab `child_frac` and emits one notch per detent, dropping the remainder on a direction change . Three `xdotool click 4` gave **6 reports before** and **3 after**.

## 2026-11-07 — the toast lives 8 s and no key takes it out

The toast lived 3.5 s, and a notification's toast could be dismissed at 3 s by the first key delivered to the child — both short, since the toast carries the *content* of a notification whose *signal*, the badge, already lives longer. There is one lifetime now: `TOAST_DUR` is 8 s for every toast and `NOTIF_FLOOR` is the same constant, so a key never acknowledges before the toast would have left. The early-dismissal path went: `Toast` lost its `notif` flag and `ack_notifs` answers for the badges only. A child printing `OSC 9` two seconds in: pixels differ up to **7.5 s** and are **0 at 8.6 s**.

## 2026-11-07 — the `?2026` window gets a log

The synchronized-output window was invisible: the core flipped `sync_output`, the gate held the frame, and nothing said what the child had done inside it. `SyncTrace` is pure counters with no clock — `ed[0..3]`, `el`, `home`, `stbm`, `alt`, `ris`, `decstr` — costing one `Option` test on escapes that are already rare. The app drains them into the `--debug-log` after each read, adding what the core cannot know: the **duration** between the read that opened the window and the one that closed it. A real `pi` turn in 120×34 came fully atomic (`feeds 1, 0 B`, `0.0 ms`), with the repaint done by `EL` per line and no `2J`, no `RIS`, no alt screen — and `hist+N`.

## 2026-11-07 — a repaint does not move the reader (`B41`)

A `pi` session separated the two kinds of `?2026` update: **5673** carry only `EL` and are atomic; **10** carry `ED 2` + `ED 3` + `CSI H` with no `EL`, the transcript wiped and reprinted — and those moved the view. The closing `hist` equals the window's own `hist+`, so `CSI 3J` had emptied the scrollback inside the window, `view_after_output` added the reprinted lines to the offset, and the ceiling of a brand-new history is its **top**. Rows a `?2026` window scrolled now count as **repaint** (`scrolled_sync`), and a history erased inside a window keeps the offset clamped to the lines the reader could see. Verified: at `view_off 42` the wipe ends at **42**.

## 2026-11-07 — the touchpad audit: the bar's wheel and the bar's drag

The audit behind `B40` found **two** left: the wheel's branch used the delta as a sign (and `signum() * 3.0` for a pixel delta), so any fraction of a detent was a whole tab. The bar now uses the child's rule, renamed `mouse::notches`: a detent is one notch and a touchpad fraction accumulates in `App::bar_frac`. The reorder drag ran away from a resting hand because `bar_drag` measured travel against the **press** point and never moved it; the anchor travels with the tab now, so a clamped move at the end leaves no debt. One `click 4` from tab 1 lands on tab 3, and a 2 px drag leaves the order alone.

## 2026-11-06 — M-S: F13–F24 and the numeric keypad

F13..F24 have no sequence of their own: on a PC keyboard they are F1..F12 with Shift (`kf13=\E[1;2P` in terminfo), so the base is the F1..F12 sequence and a modifier adds to it (Ctrl+F13 is `CSI 1;6P`); under kitty they have their own numbers (`CSI <n>u`, 57376..57387). The keypad was **mute**, and not only with NumLock off: winit leaves `KP_0`..`KP_9`, `KP_Decimal` and the operators out of its keysym table, so with NumLock on they arrived `Unidentified` and were dropped — `resolve_key` now falls back to the physical key there. NumLock off already worked, the keypad acting as the arrow cluster. `DECKPAM` is still a no-op, so the keypad never sends the application keypad's sequence.

## 2026-11-06 — M-E: double click selects the word, triple the line

The click count lives in the tab — anchor, count, instant: 2 takes the word, 3 the line, 4 starts over, and a click on another cell resets it — while the rule is in the core (`Term::word_span`, `Term::line_span`), testable without a display. A word ends **only at whitespace**, which is what makes a path, a `-rw-r--r--` or an `--option=value` come out whole, and a soft-wrapped line is **one** line. That forced a copy fix: `span_text` put a newline between every pair of rows, inventing a break over a wrapped line and trimming spaces that were content. With `ls -l /tmp/a.txt fim` on screen, a double click on the path gave `a=[0,6] b=[0,15]`.

## 2026-11-06 — the 1 px seam between box-drawing cells (`M-AD`)

Three rows of box drawing (`─`, `┼`, `│`) at a 9.63 px cell left **25 of 386 columns** at 83% of the ink: a dim column at every other cell boundary. The antialias causes it: the glyph sits at the fractional advance, its mask ends in a partially covered column, and the neighbour needs full ink. `draw_cell` now draws box drawing and block elements half a pixel wider on each side, but only **when the ink spans the cell** (`gw >= cw - 1`). Rounding the origin changes nothing: 2 px moves 5370 pixels, 0.37 px moves none. After: **0** dim columns, 385 of 386 at full ink, and `tools/visual.sh` still passes.

## 2026-11-06 — `OSC 7`, `?1016` and `LNM`: three cheap facts from the parser

Three escapes and modes were consumed and thrown away, none of them on the hot path: `OSC 7` is one arm in an existing `match`, `LNM` a flag where `LF` already goes, and `?1016` reuses the SGR encoder and the cell geometry. The `OSC 7` payload is `file://host/path`: the authority is dropped and the path percent-decoded, so `a%20dir` becomes `a dir`. With `?1016` the shape stays SGR and only the number changes, `grid_px` giving the offset from the same origin `cell_at` divides by. A click on a `10x19` cell arrived as `ESC[<0;6;3M`, and as `ESC[<0;56;48M` with `?1016`. `LNM` makes `LF` return to column 0; `IRM` stays out.

## 2026-11-06 — kitty flag 4: the shifted key goes in three fields

Kitty's protocol gives each key three fields — on the board, with Shift, and in the base layout, as `CSI 97:65:97;2u` for Shift+A — and only the first was sent, with the **post**-Shift code `CSI 65;2u`. Flag 4 makes the letters fixable without a layout table: `A` in `0x41..=0x5a` is `a` shifted, so the pair goes out. Shifted punctuation stays single-field on purpose: `!` has base `1` on a US board and another key on ABNT2, and an absent field is honest where a wrong one is not. Ctrl+Shift+A already travels as the base key (`97;6u`). Verified by a test in `keys.rs` and the socket: `ESC[>12u` answers `ESC[97:65:97;2u`, `ESC[>8u` answers `ESC[65;2u`.

## 2026-11-06 — `M-C`: OSC 8, hyperlink on the cell

The escape is state now: `Cell` carries `link: u16`, an index into `Term::links` (`0` = none), the span being the pair of `OSC 8`; the index and not the URI because the URI repeats in every cell, and repeated URIs share it (`ls --hyperlink` re-links every name). The width was the interesting part: with `u32` the cell went 20 → 24 bytes and `parsebench` fell from **12.26–12.43** to **10.51–10.57 MB/s**; with `u16` the field lands in padding, the cell stays at **20 bytes** and the bench reads 12.20–12.29 MB/s. Ctrl underlines every link, Ctrl+click hands the URI to `xdg-open` and only `http`/`https`/`file`/`ftp`/`mailto` are opened.

## 2026-11-06 — `M-M`: the scrollbar

An 8 px strip on the grid's right edge, only when there is history: a thumb whose height is the share of the buffer the view shows, at the bottom while following the output and at the top at the oldest line; a press jumps and the drag walks it. It is drawn **over** the last column instead of reserving a strip. The first version was 3 px and did not work: clicks near the edge started a selection, because the hit test ended at the grid's edge. Verified with `seq 1 200`: a click at the top gives `view_off=193`, and a drag to the middle lands on `view_off=97`.

## 2026-11-06 — `codegen-units` goes back to the cargo default

`[profile.release]` carried `codegen-units = 1`. `4` cut the app-only rebuild from 51 s to 31 s, but the full rebuilds after it (102 s, 115 s) measured a whole world: a profile change rebuilds 191 dependencies, and with `lto = "thin"` each extra unit becomes a module in the serial thin-link. A rematch under `schedutil` (the machine was on `powersave`, worth ~30 s a build) settled it: 18.6 s at the default, 19.3 s at 4/16, 22.4 s at all-one, with a ~19 s link floor. Runtime, 600 frames: 772.8 vs 850.0/797.6 fps at 61x18, `draw` 0.87–0.93 vs 0.87–1.07 ms — inside the run-to-run spread. Both lines gone; the binary grows 12.09 → 14.07 MB.

## 2026-11-05 — the drag paid one present per mouse event (`B4`)

`redraw()` drains the pty, builds the frame and presents **synchronously**, so a handler calling it from a motion path paid one present per event: `drag_select` and `bar_drag` twice, since `move_tab` redrew. A touchpad's ~125 events/s grew the X queue and the drag kept going after the hand stopped. Under Xvfb with `PROF`, 120 motion events per drag: selection **57 presents → 3**, tab reorder **9 → 3**. The socket was the third number: `UserEvent::Debug` asked for a redraw on every verb while `benchrun.py` polls `state` — 60 polls were 61 presents, now **0**. Keystrokes keep the immediate draw: one present per action is the latency they want.

## 2026-11-04 — B4: garbage before the tab title (two bugs, not one)

OSC 0/2 did not close on the 8-bit ST: `0x9c` left the OSC **open** and everything after entered the payload until the next `BEL`, and an `ESC` in the body was pushed back, gluing the next title inside this one — reproduced as `"GARBAGE\u{9c}\x1b]0;CLEAN"`. And in every tab the number was drawn by **Noto Color Emoji**, because the path without shaping swept the whole chain in the colour pass first and Noto maps ASCII digits to a 19x18 px bitmap, so the label came out as `b$Tb$`. `0x9c` now closes OSC and DCS/APC/PM/SOS with a guard against a UTF-8 continuation byte, `sanitize_title` drops control, zero-width and direction marks at two levels.

## 2026-11-04 — code, docs and scripts in English

322 identifiers were renamed by a curated part map (`linha`→`row`, `desenha`→`paint`), then the leftovers hunted by name: comments, user-facing strings, test names (now sentences), the 12 docs, `README`, `AGENTS.md`, the scripts, the workflows and the shaders. Left alone on purpose: `DEFAULT_CONF` keys, since a test reads each name in `CONFIG.md`; CLI flags, socket verbs and their JSON; protocol notation; the historical `arquivo:linha` of the Python repo. Four regressions came out of the mechanical pass, only one seen by the compiler — `json.loads` became `json.load` in a script only `visual.sh` runs, and `matar()` became `kill()` in `devkill.sh`, where a shell function shadows the builtin and recursed; hence the rule: never name a function after a builtin.

## 2026-11-04 — `bzmux` becomes `tortty`, in 449 places

`bzmux` became `tortty` — **TorTTY — Torbie TTY**, at `bazoocaze/tortty`; the name research lives in the unversioned `docs/NAMING.md`. The directories dropped the project name — `crates/bzmux-core` → `crates/core`, `crates/bzmux` → `crates/app`. 449 occurrences followed: `tortty_core::`, the binary, `BZMUX_*` → `TORTTY_*`, config and state paths, the socket, `WM_CLASS`, wgpu labels, the desktop entry, installer, tools, CI and packaging. Left alone on purpose: `tortty-python`, its `bzmux/*.py` citations and "the Python sibling" in prose, since renaming them would falsify history and break the other repo's `arquivo:linha`. The guard for `bzmux/<file>.py` also swallowed the slash into `bzmuxterms.py`, and places where `bzmux` was the subject got rewritten — only a read of the diff catches that.

## 2026-11-04 — a dead key composed with space lost the accent

`~` then space typed a bare space, while `~` then `a` typed `ã`. The composition happens in `xkbcommon` inside winit and arrives in `event.text`, but with space the key is still `Named(Space)`, so the encoder took the named table (`" "`) and dropped the composed text. `keys.rs` now prefers a `text` that differs from the key's base and is printable, keeping the ESC prefix for Alt; control characters are not composition, so `Backspace` still sends `\x08` as `DEL`. Measured on Xvfb (`xdotool`, child recording stdin): before, `~`+space, `´`+space and `` ` ``+space arrived as three spaces; now as `ã` `~` `'` `` ` `` (the `'` is the system Compose table). Test `dead_key_composed_over_space_keeps_the_dead_character`.

## 2026-11-04 — the tab title goes back to the cwd (`B37`)

The title followed the cwd until the first program that set its own, and after leaving `mc` or `vim` with `titlestring` it stayed on the last OSC 0/2 for good. Apps restore the title with xterm's title stack, not an OSC: `mc` sends `mc` sending `CSI 22;0t`, `CSI 23;0t`, `CSI 22;0t`, `OSC 0 mc [...]` and `CSI 23;0t` on exit, and both `22` and `23` fell into `_ => {}`. One title here, so any `Ps` of 0/1/2 saves and restores the same thing. No app change was needed: the pop restores `tortty`, which the "OSC wins, else the cwd" rule already reads as no request. After `mc`, `etc — tortty` came back.

## 2026-11-04 — the window state was lost to a panic (`B38`)

Maximize, `exit`, reopen by the shortcut, and the window came back normal: a **panic**, not a missing save. With the last tab gone, `wscards()` (reached from `redraw()` by `drop_empty_workspace`) indexed `tabs[active]` and panicked; then `exiting()` panicked killing the pty of a tab that was gone. Closing through the window manager never hit it, hence "it does not save". Now, once `exiting` is set, `window_event` returns on anything but the two events that leave the loop, `drop_empty_workspace` only sets the flag, and `exiting()` reads the tab with `get_mut`. With **Marco**, the button writes `{"max":true,...}` and the next launch is born maximized; step 8 of `tools/visual.sh` fails on the old code with `rc=101`.

## 2026-11-04 — the touchpad's inertia was a queue

`scroll_view()` drew a frame **inline** for every wheel event, and a touchpad sends ~125 events/s while the app consumed ~37/s: the rest queued in the X server and drained after the finger stopped, so the inertia was backlog. The frame is now requested, and `RedrawRequested` draws one per frame. The wheel's 3-line notch factor also applied to the touchpad, though X11 smooth valuators arrive as a *fraction* of a line — every ~15 px scrolled 3 lines; it now applies only to a notch (±1.0), and the fraction accumulates in `scroll_frac`. One 9 s gesture: 337 events, ~37/s, 0.58–2.06 lines each — the magnitude carries the finger's speed, which is why a fixed step was rejected.

## 2026-11-03 — drawing painted every line at `2r`

Every `Enter` "jumped two lines" and the cursor appeared far from the prompt — and the grid was **right**, since `state` and `stty size` agreed, so the error was in drawing, twice, both from the per-line drawing that `A17` introduced. `paint_line` positioned each quad at `y * ch` and `concat_lines` added `y * ch` **again**, so line `r` came out at `2r`; on scroll, `rebuild_rows` rebuilt `len - 1` instead of the `n` lines that came in, leaving blank bands. A distinct `48;5;N` background per line measured it: band `r` showed line `r/2` before, identity 15/15 after. A **third** error came from `resize` pushing the blank lines below the cursor into the history.

## 2026-11-03 — the damage mask has to scroll with the cache (`B6`)

`time sleep 1` sometimes left the timeline line **blank**, and dragging the mouse made the text appear — so the characters were on the grid, and what went stale was the drawing's per-line cache. Reproduced on attempt 20 of 20, 40-line grid, full: `time` writes the timeline on the last line and the `\r\n` scrolls **in the same chunk**, so the renderer rotated its cache (`cache[38] ← cache[39]`) while the damage mask stayed put. In the core, `dirty` now rotates with the content (`rotate_left`/`rotate_right`, the new line marked), and `scroll_conflict` forces whole-screen damage instead of only turning rotation off. After: 40 attempts, no divergence, `last_damage=rows: 2` per frame, so `A17` still holds.

## 2026-11-03 — B7: `StartupNotify=false` in the shortcut

- Opening from the system shortcut showed **two** taskbar entries (`tortty` and a "Starting tortty") with the pointer busy for seconds: the menu entry asked for `StartupNotify=true`, so the launcher waited for the app to say it finished (`DESKTOP_STARTUP_ID` + `_NET_STARTUP_INFO`) and tortty never said it.
- Owner's decision: the simplest way out — `StartupNotify=false` in the `.desktop`, and the "opening" notice that would be lost depended on that same answer, that is, it never worked.
- If the app one day completes the notification (`winit` has `read_token_from_env` + `with_activation_token`, and its X11 sends the `remove`), the key goes back to `true` along with the code.

## 2026-11-03 — an X error from the WSI no longer kills the app (`B5`)

A confined `tortty` exited with **134** in `set_window_title`, because `winit` keeps the last X error and `expect()`s it on the next flush; the new `TORTTY_XERR=1` probe showed Mesa's WSI leaving `BadDrawable` (Present) and **`BadAccess` (DRI3Open)** pending without a GPU. `xguard.rs` registers winit's public hook and swallows `BadDrawable`/`BadWindow`/`BadMatch` in any request, and `BadAccess` only in an extension, all of it to stderr. Measured: a confined `tortty` without a GPU stays alive 12 s, answers on the socket and keeps drawing. The rest is environment: with `/dev/dri` bound RADV presents; llvmpipe grows `drawn` with `skips 0` and a pixmap that **never changes**, so `drawn > 0` does not prove a drawn screen.

## 2026-11-02 — full SGR (C5, C6, C7)

- `Cell` gained `ul` (style 1–5) and `ul_color`; `flags` has italic, faint, blink, strikeout and overline; `SGR 22` turns off bold **and** faint like xterm, and `21` is double underline (what `bat`/`delta` want).
- Italic uses the italic face from `fontdb` and bold-italic got its own lookup (the old candidate order made "bold+italic" upright); curly/dotted/dashed are made of rectangles, since the pipeline has no curved geometry.
- Verified on screen with 14 SGR combinations in one session plus 4 new core tests (26 in total).

## 2026-11-02 — mouse reporting (F1-F6, F19, F20)

- `mouse.rs` ports `mouse.py`: button/modifier/motion, SGR (`?1006`) and the old protocol (release = button 3, coordinate saturating at 222).
- `?1005` (UTF-8 coordinate) implemented though the Python ignores it: above column 222 the old protocol reports wrong by saturation.
- `app.rs` gained `on_cursor_moved`/`on_mouse_input`/`on_wheel`; with the mouse enabled a click goes back to live before reporting (F19), and the wheel while reading history scrolls the view instead of going to the app.
- Verified by a probe that reads the **received** bytes (click 1/3 and the wheel under `?1000/?1006` → `ESC[<0;11;4M`, `ESC[<0;11;4m`, `ESC[<2;11;4M`, `ESC[<64;…M`+`m`) and with `vim -c 'set mouse=a'` (a click on line 6 moved to 7.7).

## 2026-11-02 — selection, clipboard and paste (F8, F9, F12-F16, G14, D5-D7)
- `core/src/select.rs`: absolute anchor `(line, column, generation)` and text by `span` — the selection survives scrolling and output, and dies when the history is rewritten (`CSI 3J`/RIS/reflow) instead of copying the wrong text. Drawing is real inversion, even for a cell without colour; `SGR 7` follows it.
- `clip.rs` uses `arboard` without the image feature (no `libX11`: arboard speaks the protocol); Ctrl+Shift+C/V run before the encoder (else it becomes `^C`), the middle button pastes PRIMARY.
- **Pitfall**: `xdotool` coordinates are not `winit`'s (window frame); the drag test calibrates the offset against two known points.
- Verified end to end: drag over "CCC DDD" → inversion, `state` `a=(1,0) b=(1,6)`, Ctrl+Shift+V delivering it to `cat`.

## 2026-11-02 — F1 closed on the keyboard, scroll and indicator items
- **D8**: the `↑N` indicator in the top right (inverted badge, atlas glyph) — without it, scrolling back looks like a stuck app.
- **D6/D7**: Shift+PgUp/PgDn/Home/End navigate; a real key returns to live, a modifier does not (else Shift would reset before scrolling).
- **E5**: Ctrl+Space is NUL, not `CSI 1;5 ` from the generic table; checked byte by byte with the `keys` verb, which now returns hex.
- **E9**: dead keys work already (winit composes and delivers text) — `xdotool key dead_tilde a` → `ãéù`.
- **Tooling**: `devkill.sh` sweeps this checkout's leftovers (the PID file keeps only the last), stripping the `tortty (deleted)` suffix before comparing.

## 2026-11-02 — initial grid: a lost column and the child born too early

- Symptom: `bat`, `dmesg` and `seq` "shuffled" in the first KB, and it was not the parser (the same bytes read from a file reproduced identically).
- `round(cols*cw)` asked one pixel too few (1304.4 → 1304 → 99 columns) and became `ceil`.
- The child was born before the final size, so the WM's first resize arrived while it was writing; now `apply_size` runs first and `spawn_shell` waits for the first applied size.
- Verified: `--cols 100 --rows 10` → `stty size` = `10 100`, and a 250-character line breaks at 100/100/50.

## 2026-11-02 — installer: `tortty` is the Rust one, `tortty-python` is the Python one
- The Python was already renamed in pipx, so the short name was free and this repo's `install.sh` took it, copying one file.
- It warns if the command in `PATH` is another, uses `install` rather than a symlink to `target/`, writes the `.desktop` and the SVG, and checks `--version` and `ldd`.
- The Python installer deleted `bzmux.desktop`/`bzmux.svg` as "old name" — those were the Rust ones. Proven in a temporary `XDG_DATA_HOME`, fixed in `tortty-python`, and revalidated here.
- Two bugs of mine: the mode function was named `install`, so `install -m 755` recursed (→ `do_install`); and the write test used `-w` on a directory that did not exist yet.

## 2026-11-02 — F2: reflow on resize (A22, A23)
- Before, `resize` stretched or cut each line (narrowing **ate** text on the right); now the main buffer joins the `wrapped` lines into paragraphs and re-breaks them at the new width.
- **Cut** only whitespace with the default background (`Cell::is_blank`): a space with a painted background is content — `vim`'s status bar, `git diff --color`.
- **Cursor** comes from the offset inside the paragraph, not `cy`, with a
- pending wrap; `abs_gen` rises so the selection dies instead of copying the
- wrong text.
- Proven with 6 new `reflow_*` tests and in the app: 30 paragraphs of 152 columns, `100x20 → 50x20` re-breaks without losing anything, `→ 120x20` joins it back.

## 2026-11-02 — F2: the view is not dragged by output (D10)
- Whoever scrolled into the history was pushed by arriving output; now `drain` saves `scrolled` and the history size before the `feed` and asks `Term::view_after_output` for `off + lines_that_left - lines_that_fell_off_the_ceiling`.
- Verified: `view_off` 27 → 29 → 31 with two `echo` arriving, the first visible line still `echo linha-12`; two core tests, one with `scrollback_limit = 3`.
- **F2 closed**: `CSI 3J` emptied the history but left `view_off` on a dead line; `drain` clamps it after every `feed` (29 → 0).
- Deviation on record: reflow kills the selection instead of remapping the anchor, as the Python does; remapping is `M-P`.

## 2026-11-02 — `tortty --selftest` (N6)

- A command that answers "is the emulator still whole?" without display, GPU or pty: 14 checks in `checks.rs` covering parser/cursor, autowrap and `?7l`, SGR and ED, truecolor and theme palette, DEC graphics + DA1 + CPR, alt screen and DECSTBM, history and ED3, reflow, selection over history, bracketed paste, CSI with intermediate, config, colour OSC and damage.
- It went into `tools/check.sh` (pre-commit) and into CI.
- Three of my expectations were wrong and the check caught them: backspace after `z<TAB>w` overwrites the `w`, `DECSCUSR 4` stores `(shape 1, blink false)`, and `ECH 2` leaves `"  c"`.

## 2026-11-02 — release by tag (M8)
- `.github/workflows/release.yml` (tag `v*`) builds `x86_64` and `aarch64` through `tools/release.sh` — the same command as local, not a parallel CI path.
- It checks `--check-version vX.Y.Z` against `Cargo.toml` (a tag pointing at other code is the nastiest mistake to find later), runs `tortty --version` **on the packaged binary** (on cross via `qemu-user-static`, saying so when qemu is absent), and prints the `sha256` of `tortty-<version>-<triple>.tar.gz`, the format `install.sh --from-release` expects.
- Tested locally: a 3.9 MB package extracts, runs and answers `tortty 0.1.0`; a wrong tag (`v0.2.0` with `Cargo.toml` at `0.1.0`) exits 1.
- Still missing to close M8: `windows-latest` and `macos-14`/`macos-13`, which depend on M6 (ConPTY) and M7 (Metal), both in `PORTABILITY.md`.

## 2026-11-02 — cursor blink and toast (G12, I12, K13)

Blink takes its phase from `blink_epoch` divided by 500 ms: a key or a paste relights it, `CSI 6 q` with an even shape asks for a fixed cursor and wins, and `SGR 5` text shares the phase. Captures A/B: 432 px alternate at 260 ms with `on`, identical with `off`. The config is edited in an editor that does not show our log, so errors moved on screen — `config kept — line 3: ...`, an inverted band on line 1 for 3.5 s, `(×N)` when the same message repeats. Two slips: the first tick re-parsed the file and the error came out twice, and "reloaded" looked for `config:` with a colon.

## 2026-11-02 — tabs (F4a)

`Tab` holds `term`, `pty` and what looks at them — view, selection, drag — and `App` has `tabs` with one active; `Ctrl+Shift+T`/`W` and `Alt+1..9` open and close, and the tab whose shell dies closes itself. Every tab is drained, through a bounded channel, since `yes` in a hidden tab would fill memory; only blink and view are reserved to the active one. A new tab's cwd is `/proc/<pid>/cwd` of the deepest descendant, so whoever is in front decides — `cd /tmp` and the tab is born there. The title goes OSC 0/2 → `basename(cwd)` → `tortty`; the bar is one line above the grid and disappears for a single tab; the digit is physical, since `Ctrl+Shift+1` arrives as `!`.

## 2026-11-02 — workspaces and the rest of the chrome (F4)

`parked` keeps the other workspaces whole — live pty, own grid — and switching swaps contents. The logical order is rebuilt on switch, because swapping `parked[slot]` in place scrambled the cards, which `state` showed. The sidebar appears with two or more workspaces and eats 18 columns from the grid; the tab bar still runs edge to edge on top. Left click switches, middle click closes, and a double click renames in place (`|` is the cursor, Enter saves, Esc discards). Three pitfalls: the bar was drawn at `y=0` with the origin already at `pad+bar`; `tab_at` subtracted the sidebar, which pushes the grid and not the bar; and X11 sends two events per notch.

## 2026-11-02 — sidebar and tab bar share line 1

- The sidebar started on line 2 when the bar appeared (the bar ran edge to edge and the left column had a hole on line 1); now the bar starts where the grid starts (`x0 = 0`, to the right of the sidebar) and the first card starts at `y = -bar`.
- `card_at` came along (the top of the card is `pad`, not `pad + bar`), and the order of the queries matters: `card_at` before `tab_at`, or a click on the card of line 1 became a click on the tab.

## 2026-11-02 — the backlog takes what migration does not ask for

`MIGRATION.md` carried a "proposed improvements" section and `BACKLOG.md` only pointed at it: both did half the job. Now migration answers how much is left for Rust to match Python, and the backlog holds what migration does not ask for — each item with a **trigger**: an improvement without one is a wish. First, **M-Q chrome overlay**: bar, cards and toast are rectangle plus glyph, but each is drawn in `render.rs` and hit-tested in `app.rs` — the same coordinates in two formulas, and three bugs in one week came from it. The item: a chrome as a list of elements with a declared hit test, in the same `wgpu`, when the fourth shows up.

## 2026-11-02 — the boundary: panel = parity, backlog = new activity

Both files now say it: if Python does it, it is parity and lives in `MIGRATION.md`; if not, it is new activity and lives in `BACKLOG.md` — one owner per piece of work. The audit found **44 of 252 panel lines were not parity** (25 still queued, 19 done but marked as improvement) and section 15 was a frozen second copy of the panel. After: 208 parity lines (145 done / 14 partial / 46 missing / 3 no) and **73.1%** parity, with 19 new activities, none in the panel. `M-A` (per-line damage, `view.py:330-364`) and `M-G` (kitty keyboard) were disguised parity and went back; six orphaned queue lines became `M-R` through `M-V`.

## 2026-11-02 — what was already here leaves the parity panel

Consolidation, not new work: whatever Python does **not** do and was already here left the parity panel, recorded only here — after `cargo test` (52 in core), `--selftest` 14/14 and `mc`/`vim`/`dmesg` in the manual script. Parser: G1 charset with SO/SI, wide char with continuation cell, tab stops, `?6`/`?7`, DCS/APC/PM/SOS up to ST (they leak on screen in Python), DECSC, `ESC D`/`ESC E`, `n` clamped in IL/DL/ICH/DCH/ECH. Colours: full SGR, proven with `bat` and `git diff`, OSC 4/104/110/111/112 at runtime, and a theme checked by pixel sampling against `tortty-python` (`mc`, `htop` identical). Tooling: fractional wheel delta, `?1005`, the grid pinned through WM rounding, `--prof` (100x10 asked, `10 100` from `stty`), `--selftest` in `check.sh` and CI.

## 2026-11-02 — kitty keyboard (E12-E15, E17-E20, B13)

The child turns flags on with `CSI > u`; the flags live in `Term`, per tab and stackable, and the encoder only consults — state in the core, encoding in `keys.rs`. Flag 1 disambiguates: ESC is `CSI 27u`, Ctrl+a `CSI 97;5u`, a modified arrow `CSI 1;5A`; flag 2 adds `:1`/`:2`/`:3`, flag 8 makes a bare `a` be `CSI 97u`, . Two findings came from a real keyboard: the release has to reach the encoder, though a local shortcut cannot run twice, so the shortcut stays on the press; and X11 releases Shift/Ctrl before the key, so they cannot clear the consumed-press marker, which leaked `CSI 49;1:3u`. Shift+letter stays `CSI 65;2u`, a deviation recorded in `LIMITATIONS.md`.

## 2026-11-02 — automation without `xdotool`

Instrumentation, not a feature: what was missing so `benchrun.py` and CI would not depend on a mouse and on screen capture. `state` gained `xid` (from `RawWindowHandle`, 0 on Wayland — whoever captures pixels asks the app, not X), `config`, `errors`, `dpi`, `advance`, `padding` and `pin`. `keys` now goes through the local shortcut **before** the encoder, like a physical key: `ctrl+shift+n` answers `handled:true` and no byte, `ctrl+a` still `01`. `prof` counts the pty writes at one door, and `--dump-to`, `--quit-after`, `SIGUSR1` and `SIGTERM` run off an `AtomicBool` the 250 ms loop reads. An orphan socket is removed only when `connect` refuses.

## 2026-11-02 — Wave 0 + Wave 1: reconciliation and the check battery (B3, F12, K18, K19, N2-N5)

Four panel items marked pending **were not pending code**: `B3` (C1 `0x80`-`0x9F` → 5 cells for `a\u{80}b\u{9b}c`) and `F12` (PRIMARY always, CLIPBOARD only under `copy_on_select`) proven by running; `K18` showed `--install-shortcut` as a binary flag does not exist and should not; `K19` was real code. `--selftest` went 14 → 24 checks and `cargo test` 52 → 93, each area in its own module. N4 gave the socket server a `Sink` seam (`EventLoopProxy` in the app, a channel in the test), with 8 tests. A seam was missing: the `--selftest` checks did not run under `cargo test`, so `selftest_completo` runs `run_all()`.

## 2026-11-02 — five bugs the checks found before they became routine

The serious one: `view_after_output` subtracted the discarded lines, so with the history full the view walked one line per new line, showing 43 where the anchor asked 33; the right count is `(off + d).min(len)`: the clamp handles "the line being read died". Ctrl+Space under the kitty flags returned the NUL before the kitty form and lost the modifier: `Space` enters the kitty table only with flags 1 or 8, because with flag 2 alone (`pi`) the NUL is what readline expects. `tortty --cols abc` exited **0**, so the rule moved to `cli.rs`, decided by prefix; and invalid UTF-8 on the socket gave EOF, where `from_utf8_lossy` now answers a normal `err`.

## 2026-11-02 — M-W: child death enters the `close_tab_at` path

- `Ctrl+D`/`exit` on the visible tab killed the whole app even with another parked workspace: `about_to_wait` went straight to `event_loop.exit()` and skipped `drop_empty_workspace`, which is what promotes the parked one — the shortcut had the right behaviour and the shell's natural end did not.
- Now child death calls `close_tab_at(dead)` like any close and the app exits only when nothing is left to promote (`exiting = true` + `redraw()`, with `RedrawRequested` closing the loop so it never exits mid-drawing).
- Verified both ways: 2 workspaces × 1 tab → the parked one is promoted and the socket stays; 1 × 1 → the app closes. `I20` went `partial` → `done` and `M-W` left the queue.

## 2026-11-02 — one frame per 16 ms, and nothing during a repaint (`G16`)

The app drew once per pty read, so a continuous dump raised the cost without a faster screen. `frame::Gate` (`frame.rs`) is a pure type with four tests: at most one frame every 16 ms; nothing while `?2026` is open, a frame then would show the **middle** of the repaint; the close draws at once; and a 200 ms ceiling keeps an app that opens and forgets from freezing the screen. The pty `Wake` drains **before** asking about `?2026`, or the first frame of a transaction lands inside it. On 900 doom-fire frames at 61x18, draw calls fell from 1499–1585 to 63–74, same fps (1012–1032): ~10× less CPU drawing.

## 2026-11-02 — Wave 3: the window remembers where it was (J2–J6)

`state.rs` is as pure as the `state.py`: JSON in `$XDG_STATE_HOME/tortty/window.json`, atomic tmp plus rename; nine tests without display. An explicit `--cols`/`--rows` **turns off** remembering, since that is a measurement; else the remembered state if it passes `fit`, else 980×640. The saved position is the outer one from the `Moved` event — the same `with_position` consumes — because saving the client position, as the Python documented, drops the window one title bar per run; three runs gave `120,90` with no drift. Maximized is separate state, so the file keeps `max:true` and unmaximizing gives the old size back. The schema is the Python's, so both terminals read each other's state.

## 2026-11-02 — Wave 5: the kitty images (H1–H13)

`graphics.rs` is the analogue of `graphics.py`: APC, base64, zlib, PNG (only the IHDR — the decoder stays in the app), `a=t/T/p/d/q`, `m=1`, `C=1`, `c/r/X/Y`, placements on a screen line and the lifecycle. In the app, one texture per image cached by `versao`, its own pipeline sampling RGB instead of the atlas mask, drawn **between** grid text and chrome with `linha + view_off`, so images follow the history. Two defects appeared only in real use: the pty sent `ws_xpixel`/`ws_ypixel` as 0, where `icat` reads the resolution, and the parser kept the default 10×19 cell size. Live: `kitten icat` draws, and an image pushed 31 lines into the history appears in place with `Shift+PgUp`.

## 2026-11-02 — Windows and macOS leave the panel (they become queue)
- `M6`/`M7`/`M9` (Windows/macOS/signing) were `missing` from day one, but Python never ran outside Linux — a new target is queue, not migration, so they became `M-X`, `M-Y`, `M-Z` (signing last: without a compiled target there is nothing to sign).
- What stays is what Python delivers: `M4` (Wayland) and `M5` (GL, since GTK runs without Vulkan); `M2` stopped promising ConPTY in the same API, `M8` is Linux x86_64/aarch64.
- Panel: 194 done / 3 partial / **5** missing / 3 no = 205, **95.4%**; missing `A17`/`G17`, `G8`, `M4`/`M5`.
- Pointers fixed in `LIMITATIONS.md`, `INSTALL.md` and `PORTABILITY.md`, which now says analysis, not queue: the **how** lives there, the **when** in the backlog.

## 2026-11-02 — Damage in drawing (A17/G17) and the GL backend (M5)

`damage.rs` (new, 11 tests without display) decides per frame between "everything" and "these lines" from an `Assinatura`: tab (a monotonic identity), columns, visible lines, history scroll, selection, blink phase **when there is an SGR 5 cell in view**, theme generation and fg/bg. Equal signature and the line-by-line `dirty` holds; different and the whole frame is rebuilt. Damage is consumed **only when the frame was presented**. `G17` stays `partial` on purpose: building is per line, but the draw is still the whole screen, since the swapchain does not guarantee the previous frame. `M5` had three real defects — no display handle, `PreMultiplied` alpha on GL, and the first adapter.

## 2026-11-02 — a session inside bubblewrap, and what it has to withstand

One session inside bubblewrap turned up three findings, and the heaviest became queue (`M-AA`). Drawing without a GPU (`$HOME` read-only, no `/dev/dri`) brings the app up, but **no frame**: every frame is `skipped`, so diagnosis and software fallback go to `M-AA`. State without writes failed without blowing up, but silently; it now says so on stderr, and `save_in_impossible_place_does_not_blow_up` covers it. Installing into a blocked target: `install.sh` exits 1 with `sudo`'s dump, a `$HOME` target without write permission no longer escalates — it suggests `--prefix <writable dir>`. Least privilege: a `ro` `$HOME` makes the bind `ro`, and `CARGO_HOME` in `/tmp` gives the build what it needs.

## 2026-11-02 — A17 closed: damage became real partial drawing

`A17` was `partial` because the logic existed and nothing was saved: `state` showed **20 lines rebuilt per written line** on a 20-line grid. Four fixes followed: a full-screen scroll became `scroll_shift`, shifting the finished lines and rebuilding only the blank coming in; `IL`/`DL` mark from the cursor to the end of the region; `ED 0`/`ED 1` rebuild only the side they erase; and a net displacement of zero forces a rebuild through `scroll_conflict`. The instance is built relative to the line, so a finished line runs as it is. At 60x12, `echo UMA` went from 20 lines and a global frame to **1 line**; `mc`, to 64 lines in 13 frames.

## 2026-11-02 — color emoji and CJK (G7)

Emoji and CJK were blank because the glyph did not exist, and there were **two** causes, neither a missing font: one fallback face that covered no CJK, now a chain of `sans-serif`, `DejaVu Sans`, CJK and emoji; and `query()` falling back to the generic family when the *name* was missing: "Noto Sans Symbols 2" became FreeMono, where a missing font returns `None` now. 😀 stayed blank with `Noto Color Emoji` installed because `DejaVu Sans` maps U+1F600 and produces no bitmap, and the first cmap with `gid != 0` won; resolution goes in two passes: colour bitmap over the chain, then mask. Colour needed `Atlas::new_rgba` and a draw call in the image pipeline; 872–963 fps still there.

## 2026-11-02 — M5 closed: the GL backend draws with a real GPU

- `M5` was `partial` because GL only initialized and the visual verification had died with the container's `/dev/dri`; with `/dev/dri` bound and write access, `WGPU_BACKEND=gl` comes up on `Gl AMD Radeon Graphics (radeonsi, renoir, ACO)` and draws — `last_frame: drawn`, text, colours, cursor and `mc -V` in the screenshot (the pending X error panic was llvmpipe's, not GL's).
- It is recorded in `DEBUG.md` that the first question facing "the window does not paint" is `ls -la /dev/dri`: without the nodes both backends stay on llvmpipe.

## 2026-11-02 — G8 closed: ligatures (shaping) and the `ligatures` key

`G8` was the last `missing`: `swash` rasterizes and does not shape. Measuring the fonts decided the design — DejaVu Sans Mono declares `liga`/`dlig` and **does not ligate**, Fira Code and JetBrains Mono carry only `calt` and swap each cell's glyph for a piece that joins the neighbour. So **a mono font does not merge cells**: the cell stays one character and drawing asks HarfBuzz for the right glyph with the run's context. `shape.rs` shapes per run of the same face and style, with a cluster → cell map and a cache; a single-cell run is not shaped, and the cursor breaks the ligature. Cost: **88.5 µs** per new line, **57 ns** on the cache.

## 2026-11-02 — N1, N7 and M-AA: a test that does not open a window, a test that opens one by itself

`N1`: `--selftest` only ran the core, leaving `cli.rs`, `keys.rs`, `mouse.rs`, `state.rs` and `debugsock.rs` out of reach, so `checks_app.rs` has those six and `--selftest` runs **31**. Two expectations came out wrong: `?1005` column 300 is `c5 8d` (U+014D) while the old protocol saturates at 222, and `desktop_shortcut` demands the `install.sh` contract plus the SVG embedded with `include_str!`. `N7`: `tools/visual.sh` brings up its own Xvfb with a fake `HOME`, waits for the first frame through `state` and captures by the `xid` **our** `state` reports. `M-AA`: `state` separates **`drawn`** from **`skips`** and the app warns **once** when the surface refuses the frame.

## 2026-11-02 — migration closed (and the closure paperwork)

The panel reached zero parity pending: `H17` (`t=f`/`t=t`/`t=s`), `H18` (animation) and `H19` (sixel/iTerm2) were marked `no` with `ref` saying "they do not exist" — Python does not have them either, so by the panel's own rule they could not be there. They left as `B1`, `B2` and `B3`, because the decision stopped being "we will never do it" and became "when someone needs it", . Five `done` lines were not parity either and left the panel: **195/195 = 100%**, area 8 closed at 13. `§16` became the record of the order the migration followed, `AGENTS.md` changed the Python rule to past tense, and the version became **1.0.0** — the one milestone the patch convention cannot express.

## 2026-11-01 — phase 1: the feasibility experiment
- Question: does rewriting in Rust solve distribution and performance? Abort criterion: "if it does not do ≥3× the Python's MB/s and does not open `vim`/`mc`, it does not pay".
- Core + app from scratch (`tortty-core` without GUI/pty/GPU, `tortty` with `portable-pty` + `winit` + `wgpu` + `swash`); 23 core tests, `vim`, `mc` and `dmesg` on screen.
- Measurement: 8–9.5× the Python in fps and MB/s on doom-fire, 29–46× in drawing, `dmesg` of 1397 lines in 2.1 ms against 42.6 ms — numbers in [`BENCHMARKS.md`](BENCHMARKS.md).
- Pitfalls recorded: `pkill -x bzmux` killed the pipx one (hence `devrun.sh`/`devkill.sh` by PID file with a `/proc/<pid>/exe` check), and `request_inner_size` is a suggestion to the WM (hence `want`/`adjust_left`).

## 2026-11-01 — decision to migrate, inventory and docs

- **Decision**: migrate — the 3× criterion was beaten with room to spare, distribution too; single route `winit`+`wgpu`, without keeping the GTK stack as an alternative.
- **Parity inventory**: 4 independent surveys of the Python code (core/parser, render/colors/images, input/socket/infra, config/tabs/CLI) became the 250 lines of [`MIGRATION.md`](MIGRATION.md), each with the Python `arquivo:linha` and its state here.
- **Docs restructured** in the format of the Python project: `MIGRATION`, `BENCHMARKS`, `DEBUG`, `PORTABILITY`, `LIMITATIONS`, `BACKLOG`, `HISTORY` + `AGENTS.md`.

## 2026-11-01 — hygiene: fmt, clippy, one command

- `rustfmt.toml` and workspace lints (`all`, `correctness`, `suspicious`, `pedantic`); 113 warnings zeroed; `unsafe_code = deny` with one local `#[allow]` (`SO_PEERCRED`).
- `tools/check.sh` runs on pre-commit (`.githooks`) and in CI — the same script, so hook and CI cannot disagree.
- **Bug**: the socket's `keys` verb had a second key table (F5 came out with 1 byte, `alt+left` lost the modifier); it now calls `keys::encode_parts` — verified `tab`=1 B, `shift+tab`=3 B, `f5`=5 B, `alt+left`=6 B.
