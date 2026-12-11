# Portability (Linux, Windows, macOS)

The decision is made and what is left is engineering: the route is **`winit` +
`wgpu` + our own core in Rust**, with no system toolkit, no
Pango/cairo/fontconfig and no interpreter. What exists today is
[`FEATURES.md`](FEATURES.md).

This document is the **analysis** of each target; it is not a queue. The queue is
[`BACKLOG.md`](BACKLOG.md): Windows is `B96`, macOS is `B97` and the signing is
`B98`.

## Why this route answers the original question

Shipping across win/lin/mac is the hard part of a desktop app, and the blocker
is the **system stack**: a toolkit, a text stack and bindings, each one installed
a different way on each platform. In this route that stack does not exist:

| | previous build | Rust/wgpu |
|---|---|---|
| binary | an interpreter plus libs to install | **10.1 MB, one file** |
| OS deps | GTK3, Pango, cairo, PyGObject, fontconfig | `libc`, `libm`, `libgcc_s` (+ graphics driver at runtime) |
| font | Pango + fontconfig | `fontdb` + `swash` (scans the system, no fontconfig) |
| GPU | cairo (glamor/software) | Vulkan / Metal / D3D12 / GL through `wgpu` |
| window | GTK3 | `winit` (X11, Wayland, Win32, Cocoa) |
| pty | POSIX only | `portable-pty` (POSIX pty **and** ConPTY) |

Practical consequence: **"copy the executable and run"** works within the same
system and architecture. It does not work across systems — a Linux binary does
not run on macOS nor on Windows; you have to **compile** for each target (and
that is what the CI matrix below does for free).

## State per platform

| target | render | pty | tested? |
|---|---|---|---|
| Linux X11 + Vulkan (RADV) | ● | ● | **yes**, it is the development environment |
| Linux Wayland | ● (`Gl virgl`, GNOME/mutter) | ● | **yes**, measured 2026-11-29 (below) |
| Linux + GL (`WGPU_BACKEND=gl`) | ● | ● | **yes** — it is what the Wayland guest presented with (2026-11-29) |
| Linux + llvmpipe (software) | should work, slow | ● | **no** — next portability test |
| Windows 10/11 | D3D12 (WARP when no driver) | ConPTY | **minimal**, measured 2026-11-22 (below) |
| macOS Apple Silicon | Metal | POSIX pty | **no** — needs a macOS runner |
| macOS Intel | Metal | POSIX pty | **no** — `macos-13` runner |

## The seam, and what each target still has to answer

The boundary is **one module**: `crates/app/src/platform/`, whose rule and whose
gate are in `AGENTS.md` (`tools/platform-gate.sh` fails if `std::os::unix`,
`libc::`, `windows_sys::`, `winapi::` or `winit::platform::` appears anywhere else
in `crates/`). The app asks for a capability — `platform::try_lock`,
`platform::hangup`, `platform::shell_quote`, `platform::open_uri`,
`platform::keycap`, `platform::window_icon` — and the name of a system exists only
there. Linux has the
full implementation and it is the measured one; Windows has a minimal one
(`platform/windows.rs`), written on 2026-11-22 and measured in the same day, which
is what the next section records. macOS has none.

Measured on 2026-11-16, with the seam in place: a build for Windows stops with
**one** error instead of 35, and for macOS with **one** instead of 4. That error is
the `compile_error!` naming `B96`/`B97`. Note what the 4 macOS errors were — they
are the reason the implementation is named `linux` and not `unix`: `libc::ucred`
and `SO_PEERCRED` do not exist there, and `winit::platform::x11` is not compiled
either. **macOS is not a free ride for being a unix.**

## Wayland: what was measured

Measured on 2026-11-29 in an Ubuntu 26.04 guest (GNOME 49 over mutter,
`wayland-0`), driven over SSH: the guest's bridge for the session's environment,
screenshots through the desktop portal, keys and pointer through `ydotool`, and
the app's own `state` verb for every fact that does not need a pixel.

- It opens and draws: `Gl virgl (AMD Radeon Graphics (radeonsi, renoir, ACO, DRM
  3.64))`, the prompt on the grid, `seq 1 200` filling the scrollback (165 lines)
  with the scrollbar drawn. The GL backend is exercised by this as well, not only
  Vulkan.
- Decorations are the compositor's: mutter draws the Adwaita title bar, and the app
  has no client-side decoration path at all — it never asks for one. The bar
  carries the live title, which follows the active tab as on X11.
- Focus arrives both ways: with `?1004h` on, the child received `CSI I` and
  `CSI O` on the grid as the window took and lost focus.
- The position is the compositor's: `window_accepts_position()` answers false, so
  no position is requested, a remembered `x`/`y` is ignored, and `window.json` is
  written **without** them — size and `max` are the geometry that survives.
- Keyboard and wheel both arrive. The wheel's *count* per synthetic batch is not
  the X11 one (mutter coalesces a batch into a single axis event), which is a fact
  about the probe, not about a hand on a touchpad.
- The clipboard is the exception, and it has its own line in
  [`LIMITATIONS.md`](LIMITATIONS.md) (`LIM7`): `arboard` speaks X11 here, so copy and paste
  ride `XWayland` and mutter's bridge to the Wayland clipboard.
- The `app_id` was never set: `winit` writes the Wayland name only when
  `platform_specific.name` is present, and the seam was calling the X11 extension
  alone. The seam now names the window in both dialects. Measured caveat: on this
  GNOME the dock grouped the windows and found `tortty.desktop` even without the
  id (two instances, one icon and two dots), so the id is the **contract** —
  `StartupWMClass` is the X11 key and has no Wayland meaning — not what the icon
  hung on. What the icon hung on is the installer's pair: without
  `tortty.desktop` and `tortty.svg` the dock draws a generic gear (reproduced
  with three instances).

## Windows: what was measured, and what it refuses

The first Windows build was made on 2026-11-22 from this Linux host with
`gcc-mingw-w64-x86-64` (`cargo build --target x86_64-pc-windows-gnu`) and run in
the Windows 10 21H2 guest (build 19044) driven headless. The seam was the only
thing standing in the way: with it in place the app compiled with **zero** changes
to the feature code, so the earlier "35 errors" were all syscalls the seam had
already absorbed.

Measured in the guest, `tortty.exe` 1.0.124:

- `--selftest`: **33/33 ok**. Two checks failed first — `config_file` and
  `config_options` compared `font_family` against the literal `Monospace`, which
  only the Linux template declares; they compare against the factory parse now, so
  each system's template is the expectation.
- The window opened and drew: the grid showed the `cmd.exe` banner and prompt from
  ConPTY, `ver` and `dir C:\` answered, and the title bar read
  `C:\Windows\system32\cmd.exe - tortty`.
- Adapter: `Dx12 Microsoft Basic Render Driver (driver 10.0.19041.546)` — WARP,
  the software D3D12 device, because the guest has no GPU driver. It presents.
- Font: `Consolas 16.00px`, the fallback list resolving exactly as measured in
  2026-11-16 (no Cascadia Mono on a plain Windows 10).
- Log stamp: `tz +00:00`, because `utc_offset_secs()` answers `None` there.

What the minimal port answers with a reason instead of a stub: the debug socket
(`Listener::bind` refuses — a named pipe is the real answer), `SIGHUP` and the
last words (`B48`), the child cwd behind the title, `SIGUSR1`/`SIGTERM` triggers,
the X11 window id and `WM_CLASS`, and the keycap of the layout
(`platform::keycap` answers `None`: `winit`'s `KeyEventExtModifierSupplement` is
not implemented there, so a shortcut on a non-US layout is named by the US index —
the fallback `KeyIn::chord` keeps for exactly this case). What it does have: paths
from `%APPDATA%` / `%LOCALAPPDATA%` / `%USERPROFILE%`, the session lock over
`LockFileEx`, `cmd.exe` as default shell, Windows quoting, `notepad` as editor, one
clipboard (no PRIMARY), and a window position that Windows honours.

What follows is the list a second implementation has to answer, ordered by
severity. None of them is architectural.

1. **The debug socket** is `platform::Listener`/`Conn` (Linux: `UnixListener`,
   `0600`, `SO_PEERCRED`, and the same uid only). Windows has no unix socket: it
   needs a named pipe or TCP on `127.0.0.1`, behind the same two types and the same
   one-line JSON framing. `tools/benchrun.py` will pick the transport by the path.
2. **The runtime directory** of `--debug-socket auto` is `platform::runtime_dir()`
   (Linux: `$XDG_RUNTIME_DIR` or `/tmp`; Windows `%LOCALAPPDATA%\Temp`, macOS
   `$TMPDIR`).
3. **The shell** is `platform::default_shell()` (Linux: `/bin/bash` then `/bin/sh`)
   and `platform::shell_quote` quotes what the child receives — the rule is the
   core's, one dialect per target (`quote::posix` here, `quote::cmd` where the
   shell is `$COMSPEC`, i.e. `cmd.exe`, and `--cmd` needs `cmd /c`).
   `portable-pty` already abstracts the spawn.
4. **Font scan**: `fontdb` covers each system's font directories, and the
   per-OS template names the family (or the fallback list) for that system:
   `Menlo` on macOS, `Cascadia Mono, Consolas` on Windows. What is still
   Linux-shaped is the **preference chain** behind a generic `font_family`
   (DejaVu, Liberation, Noto): it is the last resort, and on a system without
   them the chain ends on fontdb's own "monospace".
5. **The directories** are the seam's: `config_dir` (Linux `$XDG_CONFIG_HOME` or
   `~/.config`; Windows `%APPDATA%`, macOS `~/Library/Application Support`),
   `state_dir` (`$XDG_STATE_HOME` or `~/.local/state`; Windows `%LOCALAPPDATA%`),
   `dump_path`, `home`.
6. **Clipboard and IME**: the clipboard is in and it is the seam's
   (`has_primary`, `primary_get`/`primary_set`, `arboard` under them); on Wayland
   it rides `XWayland`, which is a limit of its own
   ([`LIMITATIONS.md`](LIMITATIONS.md), `LIM7`). IME is still to come — `winit::Ime`
   exists on all targets, and it is `LIM22`.
7. **Bracketed paste / terminal modes**: nothing to do, it is the parser's.
8. **Wayland**: the client does not choose the window position (it never will).
   Geometry persistence on Wayland stores size and maximized, not `x`/`y`.
9. **No answer exists for three capabilities**, and each one has to be honest
   instead of emulated: the cwd of the front process (Linux reads
   `/proc/<pid>/cwd`; Windows has no `/proc`), the farewell of `SIGHUP` (`B48` —
   ConPTY kills the tree), and an editor from `$VISUAL`/`$EDITOR`. The seam returns
   `Option`/`Err` with the reason; what a user meets as a limit is `LIM9`–`LIM12` of
   [`LIMITATIONS.md`](LIMITATIONS.md).

## Distribution

Recommended path, in this order:

1. **GitHub Actions with a matrix** — **it already exists for Linux**
   (`.github/workflows/release.yml`, tag `v*`): `x86_64` and `aarch64`, using
   `tools/build-release.sh` (the same command as locally) and publishing
   `tortty-<version>-<system>-<machine>.tar.gz` + `SHA256SUMS`, which is exactly what
   `./install.sh --from-release` downloads. `aarch64` runs under
   `qemu-user-static` in CI so that `--version` counts as verification. When
   M6/M7 close, `windows-latest` and `macos-14`/`macos-13` enter as two more
   lines of the same matrix — free while the repo is public; a macOS minute on a
   paid runner counts 10x.
2. **`lipo`** for a universal binary on macOS (arm64 + x86_64) — a simple `.app`
   or a loose binary + `.dmg`/`.zip`.
3. **Signing**: on Apple Silicon every executable needs a signature, but the
   linker already applies an *ad-hoc signature* on arm64 — what comes out of
   `cargo build` runs. What does **not** run without intervention is a binary
   downloaded from the network that is not notarized (Gatekeeper): the user needs
   "Open Anyway". To avoid that friction there are two ways out, and **neither is
   a "store"**:
   - **Apple Developer Program** (US$ 99/year) → notarization → double click
     opens with no warning. It is the only "clean" way.
   - **an installation that bypasses the quarantine**: a `curl | sh` script that
     builds from source, or a Homebrew *tap* that builds. Then there is no
     `com.apple.quarantine` on the file and the Gatekeeper does not get involved.
     Less comfortable, zero cost.
4. **Windows**: a `.zip` with the `.exe` works directly (SmartScreen complains
   about the missing signature — `signtool` with an OV/EV certificate solves it,
   if it is worth it). ConPTY is native since Windows 10 1809.
5. **Linux**: static binary (`musl`) per architecture, `.deb`/`.rpm`/AUR later.
   It is not a priority: on Linux the user compiles.

Cost of Windows/macOS without a store: **one `.zip` on GitHub Releases**. What
hurts is notarization (macOS) and signing (Windows), both optional for own use
and for whoever uses `curl | sh`.

## Decision

Single route, no bifurcation: `winit` + `wgpu` + our own core. Linux X11 is the
development target and the only tested one; the other two enter through CI when
the feature set is complete enough (not before: a port without features is
rework). What is **not** done: cross-compiling macOS from Linux (`osxcross`
requires the Apple SDK, it is fragile and does not pass review), nor keeping the
GTK stack as an alternative.
