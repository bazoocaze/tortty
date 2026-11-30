//! The platform seam: the **only** module that names an operating system.
//!
//! Window, GPU, pty, fonts and clipboard are already portable behind their
//! crates (`winit`, `wgpu`, `portable-pty`, `fontdb`, `arboard`). What is not
//! portable is a handful of syscalls, paths, signals and shell details, and those
//! used to be spread over `debugsock`, `state`, `pty`, `main`, `app` and
//! `xguard` — 35 compile errors on a Windows target, 4 on macOS, each one
//! discovered by a build.
//!
//! The criterion, and it is the whole rule:
//!
//! > `platform` names the operating system; the rest of the code names the
//! > **capability**.
//!
//! So the app asks `platform::try_lock`, `platform::hangup`,
//! `platform::shell_quote` — never `flock`, `SIGHUP` or POSIX quoting. What the
//! implementation does not have (a Windows lock is not `flock`, macOS keeps no
//! `/proc`) comes back as `Option`/`Err` **with the reason**, instead of a silent
//! `#[cfg]` in the feature code.
//!
//! Policy per system is *not* here: the keyboard chords, the default font and the
//! shell name are data, and they live in `crates/core/defaults/` (the four
//! template files, chosen by `config::Os`).
//!
//! `tools/platform-gate.sh` (a step of `tools/quality-check.sh`, so hook and CI
//! agree) fails on both ways of naming a system outside this directory: the
//! syscall or system crate (`std::os::unix`, `libc::`, `windows_sys::`,
//! `winapi::`, `winit::platform::`) and the `cfg` that branches on the target
//! (`cfg(target_os = "linux")`), which compiles everywhere and therefore no
//! cross-target build would ever report.
//!
//! Linux is the measured target: it is where the app is developed and where every
//! number in `docs/BENCHMARKS.md` was taken. Windows has a minimal implementation
//! (`windows.rs`, enough to open the window, draw and run the shell through
//! ConPTY) whose facts are unmeasured until it runs in the Windows VM — the debug
//! socket as a named pipe, `SIGHUP` and the child cwd are the capabilities it does
//! not answer yet. macOS stays `M-Y` in `docs/BACKLOG.md`; the analysis of each is
//! in `docs/PORTABILITY.md`.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(target_os = "linux")]
pub use x11::install as install_error_guard;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!(
    "tortty has no `platform` implementation for this target: Linux and Windows have one (Windows minimal, measured on 2026-11-22), macOS is M-Y in docs/BACKLOG.md (analysis in docs/PORTABILITY.md)"
);

/// The window icon, from the same drawing the installer puts in the theme.
///
/// The two are **not** the same fact, and that is why this exists: the menu, the
/// dock and Wayland take the icon from `tortty.desktop` plus the theme, while the
/// X11 window list reads `_NET_WM_ICON` — a property of the window itself. Without
/// it the taskbar draws the generic window glyph even with the icon installed
/// (measured 2026-11-29 on MATE, next to a `virt-manager` that had the property and
/// its icon). `winit` writes `_NET_WM_ICON` on X11 and `WM_SETICON` on Windows; on
/// Wayland it answers `NoIcon`, where the `.desktop` is what matters anyway.
#[must_use]
pub fn window_icon(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    match icon() {
        Some(icon) => attrs.with_window_icon(Some(icon)),
        None => attrs,
    }
}

/// 64x64 RGBA, rasterized once from `assets/tortty.svg` with librsvg
/// (`GdkPixbuf.new_from_file_at_size`) and committed beside it: the icon has to
/// exist before the window opens, and no desktop agrees on how to read an SVG
/// out of a window property.
fn icon() -> Option<winit::window::Icon> {
    let (width, height, rgba) =
        crate::img::decode_png(include_bytes!("../../../../assets/tortty-64.png"))?;
    winit::window::Icon::from_rgba(rgba, width, height).ok()
}

#[cfg(test)]
mod icon_tests {
    /// The icon is a build-time asset, so a broken PNG would only show as a
    /// missing taskbar icon on somebody else's desktop: this is the test that says
    /// it decodes, at the size the WM expects, with its transparency intact.
    #[test]
    fn the_window_icon_decodes_with_its_alpha() {
        let (width, height, rgba) =
            crate::img::decode_png(include_bytes!("../../../../assets/tortty-64.png"))
                .expect("assets/tortty-64.png decodes");
        assert_eq!((width, height), (64, 64));
        assert_eq!(rgba.len(), 64 * 64 * 4);
        // the rounded corner is outside the window body: transparent
        assert_eq!(rgba[3], 0, "the top-left corner is outside the frame");
        // the centre is the window body: opaque
        let centre = ((32 * 64) + 32) * 4;
        assert_eq!(rgba[centre + 3], 255, "the middle of the icon is the body");
    }
}
