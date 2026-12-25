# Development: tools, verification and pitfalls

Operational manual. **Read before running any graphical tool**: the first item
below already cost someone their work terminal.

## Never `pkill` — PID file, always

`pkill -f tortty` kills the **shell that called** the command, because the
pattern appears in its command line. `pkill -x` was the one that hurt: while two
builds shared the same binary name, it killed the installed app and not the dev
binary — that is how a `pkill` here brought down the user's terminal session. The
rename removed the collision, but the rule stands: nothing here kills by name.

The tools only kill a registered PID, checking `/proc/<pid>/exe` first:

```sh
./tools/devrun.sh --cmd 'mc' --cols 100 --rows 30 --debug-socket /tmp/tt.sock
./tools/devkill.sh            # kills only the PID from /tmp/tortty-rs.pid
./tools/devkill.sh --status   # shows life/exe without killing
```

`devrun.sh` refuses to start if a live process with that PID file already
exists (it avoids two instances fighting over the same socket).

The debug instance also gets a **state of its own**: the script exports
`XDG_STATE_HOME` to `${TORTTY_RS_STATE:-<pidfile minus .pid>-state}`
(`/tmp/tortty-rs-state` by default), so the window being tested never takes the
lock of the hot session nor overwrites its `window.json` and snapshots (`B46`).
Point it elsewhere with `TORTTY_RS_STATE=/dir`, and wipe the directory when the
probe wants a clean start.

## Probes (what you can turn on without recompiling)

| probe | effect |
|---|---|
| `--cmd 'CMD'` | runs `sh -c CMD` instead of `$SHELL` |
| `--cols N --rows N` | initial size in cells (the WM may adjust it) |
| `--font-family`, `--font-size PT`, `--dpi N` | font in points; `--dpi` is `Xft.dpi` |
| `--scrollback N` | cap on history lines |
| `--no-vsync` | draws as fast as possible (measure throughput) |
| `--prof` | turns on the `draw`/`parse`/`pty`/`proc` counters (queried by `prof`) |
| `--debug-socket PATH\|auto` | JSON introspection socket (`auto` = `$XDG_RUNTIME_DIR/tortty-<pid>.sock`) |
| `--debug-log FILE` | the event log — one line per event, four columns ([`The event log`](#the-event-log)) |
| `WGPU_BACKEND=gl\|vulkan` | forces the `wgpu` backend (escape valve for a problematic GPU) |
| `WGPU_ADAPTER_NAME=…` | picks the adapter (useful to test llvmpipe) |
| `SHELL=…` | default shell when there is no `--cmd` |

## The event log

`--debug-log FILE` (or the socket's `log` verb) writes one line per event. Every
line is the same four columns, so `cut`, `awk` and `grep` work without a parser:

```
2026-11-17 22:48:08.608  info  sync     tab 2 CSI ?2026 end — 7.1 ms, reads 3, 193 B, view 0→0, hist 20 — ed2×1 home×1, pushed 20
│                       │     │       └ the message, free text
│                       │     └ the area: one word, never carrying a space
│                       └ err | warn | info
└ local time, ISO 8601 date + HH:MM:SS.mmm — 23 columns, sortable as text
```

- **`err`** cost the owner a feature (the window did not come up, the font did
  not switch); **`warn`** went on with a wound (the config was kept with errors,
  the socket is open to the machine); **`info`** is everything that happened.
  There is no filter: the file only exists when someone asked for it, and hiding
  lines from it would hide them from that person. A `toast` line takes the level
  of the box it describes — a warning on screen is a warning in the file.
- **The area** is one word: `app`, `socket`, `config`, `font`, `gpu`, `toast`,
  `image`, `sync`, `view`, `dump`, `prof`, `osc`, `clip`. A tab-scoped event says its tab
  in the message (`sync  tab 2 CSI ?2026 begin …`), because the tab is a subject
  and not a kind
  of event.
- **Only what happened** is printed: a window with no clears says nothing about
  clears, instead of eleven `×0` that hide the one counter that is not zero.
- **The prologue** is written every time a file is opened — at startup and on the
  `log` verb — and it is the line that makes the rest readable:

```
2026-11-17 22:48:05.825  info  app      tortty 1.0.114 — 50x12 cells, cell 9.6328x18.6250, font DejaVu Sans Mono 16.00px, epoch 1794966485825 ms, tz -03:00
2026-11-17 22:48:05.825  info  socket   /tmp/cc/tt.sock
```

The hour is **local**, because the reader compares the line with their own clock.
`epoch` and `tz` are what turn that local time back into an instant when two logs
have to be matched: `epoch` is the millisecond of the prologue's own stamp and
`tz` the offset of the column from UTC. The file is opened *before* the GPU and
before the socket, so a window that does not come up still says which build and
when — and why:

```
2026-11-17 22:50:57.806  info  app      tortty 1.0.115 — 50x12 cells, cell 0.0000x0.0000, font  0.00px, epoch 1794966657806 ms, tz -03:00
2026-11-17 22:50:57.806  err   gpu      surface: Failed to create surface for any enabled backend: {}
```

`cell 0.0000x0.0000` is the honest reading: there was no renderer to ask.

`platform::utc_offset_secs` is the only part of this that knows a system: the
core has no clock and the rest of the app has no timezone.

### A `?2026` window

One line when the window opens and one when it closes, with the counters of what
it carried:

```
2026-11-17 22:48:08.601  info  sync     tab 2 CSI ?2026 begin — reads 1, 0 B, view 0, hist 0 — ed2×1 home×1
2026-11-17 22:48:08.608  info  sync     tab 2 CSI ?2026 end — 7.1 ms, reads 3, 193 B, view 0→0, hist 20 — ed2×1 home×1, pushed 20
```

- `reads 1, 0 B` on an **end** line — the window opened **and** closed inside
  one pty read, so the parser never held the screen and the duration is `0.0 ms`.
  There is no `begin` line in that case: there was no moment at which it was
  holding the screen.
  A window like that which also wrote nothing (`0 B` — the read that opens it
  is not charged, so `0 B` is automatic there), pushed nothing, and carried no
  erase/reset is a **frame wrapper**, not an event — a program that wraps every
  repaint in `?2026h … EL … ?2026l` would otherwise say the same vacuous fact a
  dozen times a second — and it is not logged at all. The bar: `reads > 1 ||
  bytes > 0 || pushed > 0 || any ED/home/STBM/alt/RIS/DECSTR` — an erase inside
  the window is something the screen felt, even in a single read.
  `reads > 1` means the app took several reads to finish the frame, and then the
  duration is the time it kept us waiting.
- `ed0..3`, `el`, `home`, `stbm`, `alt`, `ris`, `decstr` — the clears and resets
  the window carried: `ed2` erases the screen, `ed3` erases the scrollback too,
  `el` is the per-line erase a repaint uses, `home` is `CSI H` to `1;1`, `stbm`
  is a scroll region, `alt` an alt-screen switch, `ris`/`decstr` the two resets.
- `hist N` is how long the scrollback is; `pushed N` is how many lines this
  window pushed into it. Whether they move a scrolled-up view depends on what the
  window is: a window that erased the screen or sent the cursor home is **drawing
  again** what is already there, and its rows are ignored (`B41`); a window that
  only writes is appending new output, and its rows count like any other
  (`B53`). `ed2`/`ed3`/`home`/`ris` are the marks that tell the two apart — `el`
  is not, because a line-by-line append clears lines too.
- `view A→B` — our view offset before and after the read.

A window that never ends is logged once as `begin` and then only at `state`
(`"sync": true`); a `RIS` inside it closes the trace with `ris×1` because a full
reset ends the DEC modes. The core counts and the app times: `SyncTrace`
(`crates/core/src/term.rs`) has no clock, and the app stamps the window when it
first sees it open.

### The `osc` lines: what arrived, what was decided

One line per trace event of the emulation — the notification/progress wire and
its refusals. The core accumulates (a bounded ring of 64: a full ring forgets
the oldest and the parser never stops for lack of a consumer); the app drains
every frame and stamps the lines:

```
2026-11-25 01:37:14.958  info  osc     tab 1 OSC 9;4 state=3 pct=- applied bar=Some((3, None))
2026-11-25 01:37:18.887  info  osc     tab 1 OSC 7501 id=- Warn "blocked — pi"
2026-11-25 01:37:19.100  info  osc     tab 1 OSC 9;4 state=1 pct=40 locked bar=None
```

- `OSC 9;4 … applied` / `repeat` / `locked` / `unknown` — the progress form and
  **why** it was treated that way: `locked` is the rich-report rule (a `7501`
  in flight with a `kind` owns the root), `unknown` a digit state the terminal
  gives no meaning to. `bar=` is what the tab shows after the decision.
- `OSC 7501 id=- …` — a notification entering the tab's list: source, the
  protocol id (`-` when the report has none), the shade and the text.
- `OSC 7501 "…" (no change)` — a report that repeated the record or was
  malformed, and `OSC 133;A — records dropped` for the prompt that clears.
- `OSC 99 held` / `no surface` / a refusal — the other `OSC 99` outcomes
  (`B72`); a lifecycle command says what it did (`OSC 99 close id=7 — closed`,
  `OSC 99 alive replied i=me:7`, `OSC 99 ? replied i=x:p=title,body:o=always`).

### The view line: who moved the reader

A window line says what the frame did, not what moved the reader *between*
frames — and a program that scrolls outside the `?2026` windows leaves no trace
there (that is how `B53` hid). So every read that **changes** the reading
position writes one extra line, with the area `view`:

```
2026-11-17 22:48:09.417  info  view     tab 1 103→104 — scrolled 1204→1205 (sync 1180→1180), gen 0→0, hist 1205→1206, open false
```

- `scrolled` and `sync` are the two counters of `view_after_output`: the
  difference is what it counted as **output**, and `sync` alone is what it
  counted as **repaint** (`B41`).
- `gen` changing means the history was erased under the reader (`CSI 3J`/`RIS`):
  the view is clamped to what was visible, never carried to the top.
- `open true` means the line was written while a `?2026` window was still open —
  rows of a frame being counted as output would be the bug.

## Visual verification without stealing the owner's screen

Opening the window in the graphical session of whoever is working gets in the
way: it comes up on top and, with `xdotool`, steals focus. The visual
verification here runs on a display of its own — the window exists, but not on
anyone's screen:

```sh
./tools/render-check.sh            # Xvfb + fixed theme + capture + comparison; exits 0/1
./tools/render-check.sh --keep     # keeps the captures in /tmp/tortty-render
```

`tools/render-check.sh` owns that recipe (display, fake `HOME` with a
`tortty.conf` of the fixed theme, wait for the first frame, capture through
`state`/`xid`, and the four pixel checks via
[`tools/pixel-probe.py`](../tools/pixel-probe.py)). To probe a capture by hand:
`tools/pixel-probe.py shot.png 100,50` (colour of one point),
`--scan X`/`--row Y` (sample per cell) and `--diff a.png b.png` (how many pixels
changed and where).

Details that save time:

- **The `xid` comes from `state`**, not from `xdotool search --class tortty`: on
  a display with more than one instance the search picks the wrong window and
  the capture comes out empty.
- **A fake `HOME`** is what installs a test font or configuration without
  touching the real `~/.config`; a separate PID file keeps `devkill` from
  bringing down the instance the owner is using.
- **`import -window`/`xwd` do not need focus** — `xdotool` is the one that needs
  it, and on Xvfb it sends it to the window of the isolated display.
- **On `Xvfb` the modifier needs `xdotool windowfocus $WID` first**: the pointer
  press arrives without it and `Shift`/`Alt` never do, so the app reads the press
  as unmodified and the probe measures the opposite of the code (measured
  2026-12-05 chasing `B88`; `xdotool key a` reaching the child through `cat` is
  the cheap way to prove the focus landed).
- **Without `/dev/dri` `wgpu` falls back to llvmpipe, and llvmpipe draws** under
  Xvfb (that is how emoji, ligature and damage were checked on 2026-11-02). It
  serves for content and geometry; a performance number is only valid on the
  GPU.

## Verification with a window (without relying on an eye)

```sh
./tools/devrun.sh --cmd 'mc' --cols 90 --rows 24 --debug-socket /tmp/tt.sock
PID=$(cat /tmp/tortty-rs.pid)
WID=$(wmctrl -lp | awk -v p=$PID '$3==p {print $1; exit}')
xwd -id "$WID" -out /tmp/x.xwd && convert /tmp/x.xwd /tmp/x.png   # look
xdotool windowactivate "$WID"; xdotool mousemove --window "$WID" 200 200
for i in $(seq 6); do xdotool click 4; done                        # mouse wheel
```

Then check **by state**, not by pixel: `state.scrollback`, `state.view_off` and
`text where=view` say whether the scroll happened. Pixel says something was
drawn; state says what.

For the keyboard, the path is the real one (`xdotool key` → XTest → winit →
encoder → pty), not the socket `keys`: `keys` tests the encoder, `xdotool` tests
the boundary.

## Introspection socket

Unix socket, one JSON request per line, one JSON response per line. `ok: true`
or `ok: false` with `err`. The protocol is stable on purpose:
`tools/benchrun.py` runs on both.

| verb | input | response |
|---|---|---|
| `state` | — | `ok` + everything a probe needs to assert **without reading a pixel**, grouped by what it answers. *Geometry*: `cols`, `rows`, `cell` `[w,h]`, `advance` (the cell's exact width, sub-pixel), `padding`, `dpi`, `side` (the sidebar width in cells, `B101`), `cursor` `[row,col]`, `cursor_px` `[x,y]`, `cell_at` `[col,row]` (under the pointer, **clamped** at 0 — the origin-space lookup that does keep the sign is `chrome::Metrics::cell_at`), `xid`, `pid`. *Text*: `title`, `cwd`, `view_off`, `pin` (the same), `scrolled`, `scrollback`, `alt`, `sync`, `font`, `font_px`. *Mouse*: `mouse_mode`, `mouse_sgr`, `mouse_utf8`, `mouse_px`. *Selection*: `sel` (`a`/`b`/`scrolled`, or `null`). *Tabs and workspaces*: `tabs`, `active`, `tab_titles`, `workspaces`, `ws`, `ws_names`, `cards_off`, `cards_visible`. *Badges*: `tabs_alert`, `cards_alert`, `notifs`, `notif`, `tabs_progress`, `status`, `marks`, `toast` (the notice on screen: `title`, `detail`, `severity`, `times`, or `null`) and `toast_queue` (how many wait behind it). *Modes*: `mode` (`terminal`/`copy`/`search`/`edit`, top of the stack). *Chrome on screen*: `search` (`[query, index, count]`) and `menu` (`items`, `enabled`, `subject`, `hover` = the lit row, `at` = the pointer, `rect` in window px). *Images*: `images`, `anims`, `placements`. *Damage and frames*: `draws`, **`drawn`**, **`skips`**, **`last_frame`**, `last_damage`, `frames_all`, `rows_max`, `all_reason`, `dirty_all`, `global_marks`, `global_why`, `dirty_rows`, `rows_built`, `cells_built`. *Config*: `config`, `config_os` (the template of the defaults that applied —
`linux`, `macos` or `windows`), `progress_show` (`none`/`title`/`bar`: where the program's progress is
drawn), `errors` |
| `text` | `where` (`view`\|`history`\|`screen`), `start`, `count` | `lines` (strings) |
| `write` | `data` (string) | `ok` (writes to the pty) |
| `drop` | `path` (string) | `ok` — the same as dropping that file on the window, quoted and written into the child (the XDND event is a one-line arm over this) |
| `keys` | `data` (spec like `ctrl+shift+t`, `f5`, `alt+left`) | `keys: [n]` bytes written to the pty |
| `resize` | `cols`, `rows` | `requested` (the grid **asked for**; check it in `state`) |
| `prof` | `on` (bool, optional) | counters: `draw_ms_call`, `draw_calls`, `parse_*`, `pty_*`, `proc_calls` (one `/proc` file access: `children` read or `cwd` readlink, attempts included) |
| `osc` | `tab` (optional, default the active one) | the last 8 OSC the parser saw, newest to oldest: `hex`, `text` (lossy), `truncated`, `title` (the resulting one). It is the probe for "why is the tab title full of garbage" |
| `notifications` | — | every tab's notification list, newest first, with the workspace and tab it belongs to: `source` (`BEL`, `OSC 9`, `OSC 777`, `OSC 99`, `OSC 9;4`, `OSC 7501`), `id`, `title`, `body`, `shade`, `text` (the one line a surface with one line uses) and `alert` (the tab is marked). It is the list as text: the list itself has no screen of its own |
| `sel` | — | `text` (what `Ctrl+Shift+C` would copy) and `block` (the selection is a rectangle, `B5`) |
| `log` | `value` (a path, or `off`) | starts the event log, moves it to another file, or turns it off — the same file `--debug-log` writes |
| `quit` | — | closes the window |

`state` is the source of truth for the harness: the response has the grid
**after** the WM, which is what matters. `resize` returns the request, not the
result — the client is the one that checks, with `state`, and that is why
`benchrun.py` insists until it matches.

**`state.title` is not the title on screen.** It is `Term::title`, what the child
asked for with `OSC 0/2` (default `tortty`); the tab bar and the window show
`Tab::title()`, which is the OSC when there is one and `basename(cwd)` otherwise.
A probe that reads `state.title` sees `tortty` and concludes the cwd fallback is
broken when it is working (found investigating B37). For the title the user
sees: `xdotool getwindowname <xid>` for the window, or `text where=view` for the
bar.

## Pitfalls

A bug of the child application (or of another program) is not a pitfall of ours:
it goes to [`EXTERNALS.md`](EXTERNALS.md), with the proof.

### winit

- **`request_inner_size` is a suggestion.** Asking for `cols * cw` pixels can
  come back 1 cell short (the WM rounds and `floor` cuts). The app keeps the
  requested grid (`want`) and corrects it in cell steps until it matches, up to
  4 attempts; without that the benchmark would measure 60x18 thinking it
  measured 61x18.
- **`RedrawRequested` is not "every frame"**: it is on demand. With `--no-vsync`
  what pulls the drawing is the `request_redraw` after each pty read; in normal
  use it is vsync.
- **`Resized` arrives with the physical size**; the grid has to be recomputed
  with the current `cw`/`ch`, and the `wgpu` `surface` reconfigured in the same
  event.
- **Keyboard**: `logical_key` matters for text; `physical_key` for modifiers and
  function keys. Using only one of the two gets accents or shortcuts wrong.
- **A composed dead key keeps the base key as `logical_key`**: `xkbcommon` (in
  winit) does the composition, the dead key itself is `Key::Dead` (no byte) and
  the result lands in `event.text` — but `~`+space arrives as `Named(Space)`, so
  whoever reads only the named table throws the `~` away (B36: the child got a
  bare space). The composed text wins over the named table whenever it differs
  and is printable; a control character (`Backspace` brings `\x08`) is not
  composition.
- **`CursorLeft` arrives mid-drag**: with a button held, the window system keeps
  delivering motion and the release outside the window (X11 automatic grab,
  Windows capture, Wayland implicit grab), yet leaving still raises
  `CursorLeft`. The app clears hover there and keeps the drag until the button
  comes up; dropping the press there would cancel tab, workspace, divider and
  selection drags at the window edge. Focus loss still drops every gesture.

### wgpu

- **`InstanceDescriptor`, `RequestAdapterOptions` and `DeviceDescriptor` changed
  shape** between versions: new mandatory fields, no default. Compile against
  the `Cargo.lock` version, not against the web documentation.
- **The `surface` must be reconfigured on every resize** (format, size),
  otherwise a frame with garbage or a `Validation Error` in the log.
- **`Limits::downlevel_defaults()` caps a texture at 2048 px, the surface
  included** — and `wgpu` answers a validation error with a **panic**. The device
  asks for `downlevel_defaults().using_resolution(adapter.limits())`: downlevel
  everywhere else, the adapter's resolution for textures. With the plain defaults,
  the first maximize on a 4K monitor killed the app with
  `Requested was (3838, 2129), maximum extent for either dimension is 2048`.
  The atlas is the exception: it stays at `ATLAS_SIZE` (2048), a glyph shelf and
  not a mirror of the window.
- **A window past the adapter's limit is still a validation error** (16384 px on
  RADV, measured with `vulkaninfo`): the surface does not scale a bigger window
  down, so there is nothing to draw into.
- **`Usage::COPY_DST` on the atlas** and `write_texture` in the same command
  that draws needs care: upload the atlas *before* the frame's render pass.
- **The atlas format is `R8`** (alpha): the shader colors by the instance
  colour. Using `Rgba8` quadruples the memory and improves nothing.

### font (fontdb + swash)

- **A colour bitmap steals a glyph from the primary**: `glyph_bitmap` exists for
  text outside the grid (bar, sidebar, badge, toast) and resolves colour →
  mask. If the colour pass walks the entire fallback chain before any mask, a
  font that maps ASCII wins: **Noto Color Emoji** maps digits and returns a
  19x18 px bitmap, so the tab number became a two-cell rectangle. The right
  order is the cell font first (colour and mask in the same face) and only then
  the chain; the grid does not suffer from this because it picks the face by
  the cmap (`face_of`). Test: `digit_comes_from_primary_as_mask`.
- **There is no fontconfig**: the choice is a fixed preference list + a system
  scan. A machine without a monospaced font → the app exits with a message, not
  with `.notdef`.
- **pt→px**: `px = pt * dpi / 72 * scale_factor`. It is what makes the cell
  match Pango/GDK (`Xft.dpi`); getting it wrong misaligns the grid by 8%.
- **Metrics** come from the `M` glyph, not from `font_extents`: it is what the
  terminal needs (advance width), not the typographic box.

### pty

- **`CommandBuilder` does not inherit the `cwd`** on its own: without `cwd()`,
  `mc` opens in `$HOME` even if the app was called from another directory.
- **The exported `SHELL`** is what actually runs (`--cmd` swaps the command, not
  `SHELL`): the child inherits the whole environment and starts lying about
  itself.
- **`TERM=xterm-256color`** and **`COLORTERM=truecolor`** must be exported;
  without them `mc` draws in 8 colours and `vim` does not turn on truecolor.

### parser / grid

- **Pending wrap**: after writing to the last column, the next character wraps
  the line — and a `\r\n` right after it **must not** count as a second wrap. TUI
  patterns that draw up to the edge depend on it.
- **Damage is the only source of repaint.** A new path that writes a cell
  without marking `dirty[y]` does not show up on screen until something scrolls,
  and the bug looks like a parse bug.
- **Wide char at the right edge**: it does not fit, so the cell stays empty and
  the glyph goes to the next line. Writing in the middle of a wide pair (or
  erasing half of it) has to clear both cells, otherwise a ghost remains.
- **A history anchor is a distance from live, not an absolute line**: `CSI 3J`
  erases the history and an absolute anchor makes the view jump to the top.
- **`CSI 3J`/`RIS`/alt-screen switch** invalidate cursor, margins and charset:
  clearing only the grid leaves dirty state between applications.
- **`feed` with partial UTF-8**: the buffer can end in the middle of a sequence;
  keep the bytes and continue on the next call (the `dmesg` cut in the middle of
  an accented character is the test case).
- **8-bit `ST`**: `0x9c` closes OSC/DCS/APC/PM/SOS like `ESC \` (many clients
  send that instead of the 7-bit ST). It only holds when it is **not** a UTF-8
  continuation byte — `М` is `d0 9c`, and cutting there loses the rest of the
  title. An `ESC` that is not ST (inside the body) **ends** the sequence: pushing
  it back into the payload glued the `ESC ]` of the following title inside the
  title and the tab bar showed garbage before the text (B4, 2026-11-04). The
  probe is the socket `osc` verb, which returns the raw payloads.
- **Chrome text is not a terminal sequence**: the rule is a single one,
  `tortty_core::term::sanitize_title` (control, zero-width, direction marks and
  BOM out), and it holds at **two levels**:
  - *drawing*: `Renderer::chrome_text` is the only place that draws text outside
    the grid (tab bar, sidebar card, history badge, toast) and sanitizes there —
    a new chrome element inherits the guarantee without calling anything;
  - *producers*: OSC payload (`osc_dispatch`), cwd basename (`Tab::cwd_name`)
    and workspace name (rename typing and the `Enter` that confirms it) come
    out clean, because besides the screen they go to the window title, to the
    socket `state` and to the `dump` header — a `\n` in a directory name breaks
    the dump format.

## Quality (linter and formatting)

```sh
./tools/quality-check.sh              # the full ruler: fmt, clippy, test, build, parsebench
./tools/quality-check.sh --only test  # one named step (CI runs the steps in parallel)
./tools/quality-check.sh --fix        # fixes what is mechanical (fmt + clippy --fix)
```

`pre-commit` runs `--fast` on its own (installed with
`git config core.hooksPath .githooks`); CI runs the whole script. If `clippy`
complains about something the code **wants** to do, the `#[allow]` goes in the
function with the reason — not at the top of the crate, and not in a global
`#![allow]`.

Before running the GUI, remember the rest of this file: killing a process is by
PID file, and `pkill` by name brings a session down.

### Mouse

`mouse.rs` is pure: it translates `(button, col, row)` into protocol bytes. What
decides whether the event goes to the child is the `Term` (`mouse_mode`
0/1/2/3, `mouse_sgr`, `mouse_utf8`, `mouse_px`). The socket `state` exposes all
four, which is how you find out, without guessing, whether the app turned the
mouse on and in which dialect.

`?1016` is the SGR shape with the numbers in pixels instead of cells: the
encoder keeps the shape and the caller fills `col`/`row` with pixel offsets from
the grid origin (`App::grid_px`, the same origin `cell_at` divides by the cell
size).

**Pitfall**: `xdotool key`/`keydown` under `Xvfb` goes **nowhere** without
`xdotool windowfocus $XID` first — there is no window manager to give the window
focus, so the app never sees `ModifiersChanged` and a probe of anything that
depends on a modifier (the `OSC 8` underline, Ctrl+click) reports "nothing
happened" for the wrong reason.

Probe that closes the loop (what the app *received*, not what it did):

```sh
./tools/devrun.sh --cmd 'python3 /tmp/mtest.py' --cols 60 --rows 12 --debug-socket /tmp/tt.sock
# mtest.py does tty.setraw(0), turns on ?1000/?1006 and prints the hex of what arrives
xdotool mousemove $((X+120)) $((Y+60)) click 1
# read the screen: {"cmd":"text","where":"view"} -> 1b5b3c303b31313b344d = ESC[<0;11;4M
```

### Chrome: line 1 and the left column

Two bands of the window are not grid, and both live in the same space as the
shader `origin` (`pad + bar`, `pad + side`), which is the source of almost every
coordinate bug:

| band | drawing | click test |
|---|---|---|
| tab bar (line 1, to the right of the sidebar) | `y0 = -bar`, `x0 = 0` | `tab_at`: `py` in `[pad, pad+bar)`, `x` from `pad+side` |
| sidebar (left column, from line 1) | `y0 = -bar` on the 1st card | `card_at`: `px < pad+side`, `i = (py - pad) / (2.4*ch)` |

The bar **disappears** with a single tab (`bar_h = 0`), so everything that
depends on it has to ask `bar_h(ch)` at the time — and the grid gets the line
back when it goes away. The card is 2.4 lines tall: to click the second one, the
`y` is ~1.5 lines below the first, not half a line.

Origin correction, when the click lands on the wrong band: move the mouse and
read `cursor_px`/`cell_at` from `state` (it is exact, no frame offset) and derive
`side = px - col*cw`.

### Initial grid size

Two pitfalls together, and both look like "scrambled text in the first second":

1. Asking for the window at `round(cols*cw)` gives **fewer** pixels than the grid
   needs (100 cells of 13.044 px = 1304.4 → 1304 → 99 columns). That is why the
   request is `ceil`.
2. The child used to be born before knowing the final size; the first WM
   `resize` arrived with the child already writing, and what was on screen kept
   the old width. Now `apply_size` runs first and `spawn_shell` only happens at
   the first applied size.

Probe: `tortty --cmd 'stty size'` has to print exactly `<rows> <cols>` of the
request, with no resize afterwards.

### Keyboard

The socket `keys` verb goes through the **real encoder** and returns the bytes
in hex, which is how you check `Ctrl+Space` (NUL), `Alt+←` (`CSI 1;3D`) and `F5`
(`CSI 15~`) without guessing:

```sh
python3 -c 'import socket,json; s=socket.socket(socket.AF_UNIX); s.connect("/tmp/tt.sock");
s.sendall(b"{\"cmd\":\"keys\",\"data\":\"alt+left\"}\n"); print(s.recv(999))'
```

Careful when testing: `ctrl+c`/`ctrl+\\` kill the child (`SIGINT`/`SIGQUIT`), the
app closes with it and the client is left reading from a dead socket. Use a child
that ignores the signals (`sh -c 'trap "" INT QUIT; sleep 200'`).

A shortcut that does not fire on a non-US keyboard is a question about what the
window system handed over, and guessing it from the label on the keycap is how a
fix becomes fragile. `tools/show-keys.sh` opens a window and prints one line per
key press — `phys`, `logical`, `unshift`, `text`, `mods`, `loc` — with
`unshift` being `KeyEventExtModifierSupplement::key_without_modifiers`, the keycap
of the layout in force. On ABNT2 the key printed `[` arrives as `Char("{")` with
`c+s`, carries the US index `BracketRight`, and `unshift` says `Char("[")`: that
is the name a chord must be matched by. The tool depends on `winit` alone (no
`tortty-core`, no config), so a disagreement between it and the terminal is a
fact about the terminal.

Dead keys have no code of ours: `winit` delivers `Key::Dead` (which generates no
byte) and then the composed text in `event.text`. Test with
`xdotool key dead_tilde a` and read the screen through `text`. The second key
still travels as the base key: `dead_tilde space` arrives as `Named(Space)` with
text `~`, which is why a child that records its stdin (`--cmd 'cat > file'`) and
a `Return` at the end is the probe that shows the bytes and not just the screen
(B36).

## The ruler never deletes anything

```sh
./tools/target-prune.sh              # cleans our crates when target/ passes 4 GB
./tools/target-prune.sh --dry-run    # says what it would do
```

`target/` grows on its own. The version is part of the artifact identity hash, so the
build that follows a release bump writes to a new path and the previous copy stays —
nothing in cargo collects it (124 bumps reached 52 GB). The dependencies do not grow:
`Cargo.lock` pins their identity, so their path never changes, and they are what a
cold build pays for. `target-prune.sh` therefore cleans `-p` our crates only, read
from the manifests under `crates/`, and leaves the dependency tree alone.

It is housekeeping, not a check: it is not a step of `quality-check.sh`. It runs by
hand, or at the end of `make-release.sh`, which is where the bump happens. Measured:
635 MiB back from a two-version tree, 4.9 s to rebuild.

## Measurement

See [`BENCHMARKS.md`](BENCHMARKS.md) — it is the only place with numbers. Flow
summary: `parsebench` for the parser, `tools/benchrun.py` for the app,
`tools/bench.sh` for the ladder.

For a probe of the socket or of the keyboard (`xdotool`, `state`, `text`) the
**debug** binary is enough: `cargo build -p tortty` takes seconds against the
~50 s of `cargo build --release`, and nothing there is about throughput.
`bench.sh` is the one that needs `release`; [`render-check.sh`](../tools/render-check.sh)
runs the **debug** binary by default (`TORTTY_BIN` overrides).

## Pitfall: drawing inside an input handler turns the event queue into inertia

`scroll_view()` drew a frame inline (`redraw()` → `renderer.render`) for every
wheel event. One line of code, and it does not look expensive — but a touchpad
delivers up to ~125 events/s, so the app consumed slower than X delivered, the
server queue grew, and the view kept scrolling after the finger left the pad.
That reads as smooth-scroll inertia and is not: it is backlog. Any path that
mutates the view must `request_redraw()` and let `RedrawRequested` draw, which
is what the pty path and the frame gate already do. `ask_frame()` (`app.rs`) is
that ask; `redraw()` is only for the action paths, where one present per action
is the latency wanted. The socket verbs that only read (`state`, `text`, `prof`,
`log`, `osc`) must not draw either: `debug_read_only` keeps a poll loop from
buying a frame per request, which is what `benchrun.py` does with `state`.

## Pitfall: one input event is not one notch

`on_wheel`'s branch for a child that reports mouse used the delta only as a sign:
every `MouseWheel` became a full notch, so a touchpad — fractions of a detent at
up to ~125 events/s from X — scrolled dozens of screens on a whisper of the
finger (`B40`, 2026-11-07). The count has to follow the **travel**
(`mouse::notches` + `Tab::child_frac`), one detent per notch. Two traps sit
beside it: X11 turns one detent into button press *and* release, two
`MouseWheel` events with the same direction (dedupe in `App::wheel_notches`), and
no protocol has a wheel release — `mouse::encode` drops it, because a TUI that
counts every report rolls twice. Probe without the owner's display: Xvfb plus a
child that writes `?1000h`/`?1006h` and logs what arrives, then `xdotool click
4` three times — three `<64;…M` and nothing else.

The same rule holds for the two places where the **terminal** owns the wheel and
a step: the tab bar cycles a tab per notch (`App::bar_frac`), and the history
accumulates in `scroll_frac`. A `signum()` on a delta is the smell — it turns a
fraction of a detent into a whole step, and with a touchpad the events are many
and the steps are wrong.

## Pitfall: a drag anchor that does not move spends the same travel twice

`bar_drag` compared the cursor with the x of the **press** and reordered by the
whole steps that travel was worth — but never moved the press point. The travel
stayed there, so the next motion event spent it again: one label of movement
moved the tab one place, and then every following pixel walked it to the end of
the bar with the hand standing still (reported as "the slightest movement throws
the tab to the other side", 2026-11-07). The anchor has to travel with the tab
(`mouse::drag_crossed` returns the destination **and** the consumed travel), and
what it carries is the distance the tab actually moved: at the end of the bar a
clamped move must leave no debt, or the next event pushes it back.

## Pitfall: a pending X error kills the app in `set_title`

Symptom, on X11:

```
thread 'main' panicked at winit-0.30/src/platform_impl/linux/x11/window.rs:1028
Failed to set window title: XError { description: "BadDrawable (invalid Pixmap or
Window parameter)", error_code: 9, request_code: 149, minor_code: 4 }
```

`winit` treats **any** X error received during a `flush` as fatal and attributes
it to the call that was being made. When the Mesa WSI (llvmpipe, without
`/dev/dri`) creates and destroys pixmaps on our connection, a pending error is
left over and the next `ChangeProperty` (title) takes the blame — the window dies
even though it is healthy, and the error is not its fault.

How to confirm: `RUST_BACKTRACE=1` shows `sync_title` in the stack, and the app
**runs normally** with the probe below.

Probe: `TORTTY_NO_TITLE=1 tortty` (does not touch the window title). It is a
debugging probe, not configuration — it only exists so you can use the terminal
while investigating.

## Pitfall: a panic on the way out is invisible from the `.desktop` shortcut

Launched from the menu, tortty has **no stderr**: the entry is `Terminal=false`
and nothing captures the output, so a panic during the shutdown looks exactly
like a normal close — the window disappears and the only trace is an exit code
nobody reads. That is how B38 read as "the window state is not saved": the app
was dying on the way out, before `window.json` was written. The same silence
covers any failure that only shows on the way in (font, GPU, config).

How to see it: run the installed binary from a shell (`~/.local/bin/tortty`) and
close it the same way, or append `2>/tmp/tortty.err` to the `Exec=` line while
investigating. The gate is step 8 of [`render-check.sh`](../tools/render-check.sh): it closes
by the shell ending and fails on `rc=101`.

## Pitfall: GL without a display handle, and `alpha_mode`

Two things that only show up in the GL backend:

- `InstanceDescriptor::new_without_display_handle_from_env()` makes EGL reply
  `gl not compatible with provided surface`. The display handle is not optional
  for EGL; the instance is created with
  `new_with_display_handle_from_env(Box::new(window))`.
- `alpha_mode: caps.alpha_modes[0]` picked `PreMultiplied` on GL and the window
  came out translucent. A terminal is opaque: explicit
  `CompositeAlphaMode::Opaque`.

The backend and the board chosen appear in the first line of the log:

```
tortty: GPU: Vulkan llvmpipe (LLVM 20.1.2, 256 bits) (driver llvmpipe)
```

## Degraded sandbox: a window that paints nothing

**Before investigating drawing, check `/dev/dri` with `ls -la /dev/dri`.** Without
the device nodes `wgpu` only has llvmpipe. Under a display of its own (Xvfb)
llvmpipe **draws** — `tools/render-check.sh` passes without `/dev/dri`. In the owner's
real session, on 2026-11-02, the container without `/dev/dri` made the pty and
the socket work with the window **receiving no frame**.

The first field to look at is the pair that separates the two causes:

| `drawn` | `skips` | `last_frame` | reading |
|---|---|---|---|
| > 0 | 0 | `drawn` | it drew and presented |
| 0 | > 0 | `skipped (timeout/occluded)` | drawing runs, the **surface** refuses: environment (compositor/WM/sandbox), not the app |
| 0 | 0 | `none` | the app did not even get to draw: see the log (`tortty: GPU:`), pty and config |

**`drawn > 0` does not prove the screen drew.** Measured on 2026-11-03 inside a
bubblewrap container without a GPU: with `WGPU_BACKEND=gl` the counter went up
(`drawn 5`, `skips 0`)
and the window's own pixmap **did not change a byte** — a present that returns
success and does not paint. The test that does not lie is comparing the window
with itself:

```sh
xwd -id <xid> -silent -out /tmp/a.xwd      # xid comes from the socket `state`
# ... make the app paint something (the `write` verb) ...
xwd -id <xid> -silent -out /tmp/b.xwd
cmp -s /tmp/a.xwd /tmp/b.xwd && echo "does not paint" || echo "paints"
```

When the surface refuses the frame, the app writes **once** to stderr:

```
tortty: the surface is not presenting (timeout/occluded) — the app draws, but the
frame does not reach the screen. A confined environment without a visible GPU
usually looks like this: check /dev/dri, and bind the GPU device into a container;
see docs/DEBUG.md
```

Signals in the log, in this order, when it is the sandbox:

```
_amdgpu_device_initialize: amdgpu_get_auth (1) failed (-1)
libEGL warning: egl: failed to create dri2 screen
MESA: error: Failed to attach to x11 shm
```

Practical consequence: **visual verification is not trustworthy in that state**.
In that case the gate is another one: `tools/render-check.sh` on an Xvfb (pixel proof
without depending on the owner's display), plus what does not depend on pixel —
`state` (grid, cursor, images, `drawn`/`skips`/`rows_max`/`last_damage`),
`--selftest`, `cargo test` and `parsebench`.

In the same sandbox, the **`cargo` cache has been read-only**
(`/home/user/.cargo/registry`): a new dependency failed with `Read-only file
system (os error 30)`. Today a bind that allows writing there frees the directory,
and without it the workaround is `CARGO_HOME=/tmp/cargohome` (a copy of `~/.cargo`
on tmpfs).

### The three terminals inside that container (measured on 2026-11-02)

Same sandbox, no `/dev/dri`, everything on llvmpipe. The difference between them
is error policy, not the capacity of the environment:

| terminal | what happens | how it was found out |
|---|---|---|
| `kitty 0.48.2` | **opens and draws**; it only complains about DBus | `xdotool` finds the window; the log only has `glfw error 65544` (DBus) |
| `ghostty 1.3.1` | opens the window, but GL degrades: `MESA: error: Failed to attach to x11 shm` in a loop | it does not exit; the window exists and the log repeats the SHM error |
| `tortty` (Vulkan/lavapipe), up to 1.0.4 | **aborted** (134) in `set_window_title` | winit panic at `x11/window.rs:1028` |
| `tortty` since 1.0.5 | **does not abort**: the X error that is not ours is recorded and the app goes on (hook below) | the confined run alive for 12 s, answering on the socket |
| `tortty` with `WGPU_BACKEND=gl` | also does not abort, but **does not paint** (silent no-op present) | `xwd` of the window identical before/after |
| `tortty` with `/dev/dri` bound | **really paints** (`RADV RENOIR`, pixmap changes) | `xwd` before/after different |

That is: without `/dev/dri` this X server does not present a GPU surface through
the two paths `wgpu` uses — neither through Vulkan nor through GL. The app warns
about it in one line on stderr.

On 2026-12-10 the path of the frame was measured: it goes through `MIT-SHM`, and
a sandbox refuses it. `bwrap --unshare-ipc` puts the client in a private IPC
namespace, so the segment it creates is not visible to the X server, which answers
`BadAccess` on `XShmAttach`. A C probe of 40 lines (`XShmAttach` then `XPutImage`
in the same window) separates the two paths: the attach is refused and the copy
paints. Inside the same sandbox, what still paints is what sends the pixels
through the protocol instead of sharing them:

| app | how the pixel reaches the server | in the sandbox |
|---|---|---|
| `xclock` | X11 drawing requests | paints |
| Java2D (AWT, no JOGL/Skija) | `XPutImage`/`XRender` | paints |
| GTK + cairo | `XRender`/`XPutImage`, no GL | paints |
| `glxgears`, `kitty` (GLX) | DRI3 fails, the software driver copies | paints |
| `tortty` + `wgpu` GL | EGL: presents through the segment | black; `eglSwapBuffers` returns success |
| `tortty` + `wgpu` Vulkan | lavapipe WSI: presents through the segment (no DRI3) | three frames, then blocks on the fourth |

The same `bwrap` with `--unshare-ipc` removed — still no `/dev/dri`, still
llvmpipe — paints the six colours of `mockups/b95-probe` on both backends, and the
probe's `XShmAttach` is accepted. Two ways out were measured: bind `/dev/dri`
(DRI3 passes the frame by file descriptor) or share the IPC namespace. Changing
the backend is not one of them: GL and Vulkan use the same request.

### An X error from the WSI must not kill the app

`winit` keeps the last X error of the connection and `expect()`s it on the next
call that flushes (`x11/window.rs:1028`, in `set_window_title`). An error that
**is not ours** — the Mesa WSI leaves it pending while creating/destroying a
pixmap — killed the process. `crates/app/src/platform/x11.rs` registers winit's
public hook (`platform::x11::register_xlib_error_hook`) and swallows it,
recording it on stderr:

| code | where | why |
|---|---|---|
| `BadDrawable` (9), `BadWindow` (3), `BadMatch` (8) | any request | drawing: the WSI touches pixmap/window, including on request from the core |
| `BadAccess` (10) | extension only (`request_code >= 128`) | it is `XShmAttach` refused (`MIT-SHM`, major opcode 130, minor 1) — the one that killed that run |

With `TORTTY_XERR=1` the hook prints **every** X error it sees, with code,
request and whether it swallowed it — that is how the `BadAccess` on `XShmAttach`
showed up. The server assigns the major opcode; the minor names the request:

```
XERR code=10 request=130 minor=1 resource=0x4000002 swallow=false
```

Measured on the owner's server with a 15-line `XQueryExtension` probe: `MIT-SHM`
130, `SYNC` 134, `Present` 148, `DRI3` 149.

`TORTTY_NO_TITLE=1` still exists as a probe (it does not touch the title), but
since the hook it is no longer needed for the app to survive.

### Screen capture is not neutral

- **Obscured window**: `xwd`/`import` of a covered window return what is **on
  screen** at those coordinates — the content of another window. If the capture
  "does not match the app", first ask whether it is visible.
- **Pointer grab**: `import`/`xwd` grab the pointer and show a crosshair (the
  "aim mode"); if the process dies halfway, the pointer can stay stuck until the
  X client goes away.
- Consequence: capture only on a virtual display of your own
  (`tools/render-check.sh`); never on the display of whoever is working.
