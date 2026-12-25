# Roadmap

## Where it is

Prism is at version 1.3, for Windows 10 (1809 and later) and Windows 11. The [README](../README.md) lists what it does. In short:

- Region, window and screen capture, frozen or live, with a magnifier and colour picker
- Annotation in place, with undo and redo, smoothed freehand lines and a highlighter that snaps to words
- Copy, save, save as, and copying text out of a capture (OCR)
- The last region again, straight away or ready to mark up
- A Settings window with a shortcut recorder, a welcome on first start, and an importer for other screenshot apps' settings
- Replacing Snipping Tool on Print Screen and Win+Shift+S, and giving the keys back as they were
- An installer, a portable exe, and an updater that checks what it downloads
- Screen reader support in Settings, the welcome, the capture toolbar and the popups

There are macOS and Linux apps in the source as well, new and not in a release yet. They share the capture overlay with Windows, in `crates/prism-overlay`, and each has its own native shell: a menu-bar item and AppKit windows on macOS 14 and later, a tray icon and GTK windows on Linux, for X11 and Wayland. The [README](../README.md#on-macos-and-linux) says what they do differently. They're described further down, and what's said here up to that point is about Windows.

## How it's checked

Automatically, on every push to `main` and every pull request (`.github/workflows/ci.yml`). On a clean Windows machine:

- The tests. `prism-core` covers the annotation model, rendering, smoothing, settings, file naming and the update feed. The Windows app covers shortcut parsing, the updater's checks, signatures, saving files (and where a capture goes when its folder can't be written to), what the uninstaller is told about Snipping Tool's keys, and what Settings and the capture toolbar tell a screen reader. One test opens Settings off screen and works it with a real UI Automation client, the way a screen reader does, and then reads it again from a separate process.
- Clippy, with warnings as errors.
- A build with the oldest Rust the project says it supports.
- The installer and the portable exe, built and kept from each run.
- Signing, with a throwaway certificate (see [SIGNING.md](SIGNING.md)).

On clean macOS and Linux machines, the same run tests and lints each app with the shared crates, builds it with the oldest supported Rust, packages it, and starts the packaged program to draw the overlay off screen.

By hand, before a release: the installer as a silent upgrade, an uninstall and a reinstall, and the updater against a local copy of a release.

## What hasn't been checked

Plainly, so nobody has to find out the hard way:

- **Several monitors, and monitors at different scales.** The code is written for them, and the overlay spans every monitor, but it has only been run on one monitor at a time.
- **HDR displays.** Captures are taken with GDI, which is known to come out washed out on an HDR desktop. Nothing handles that yet.
- **Real screen readers, day to day.** What Prism tells UI Automation is tested, and Narrator and NVDA both read from that. Nobody has yet used Prism through either for real work. Popups are announced with a notification, which NVDA may not read out from an app in the background. Drawing on a capture is done with the mouse, and has no keyboard-only way yet.
- **A signed release.** The signing steps are tested with a certificate made for the test. No release has gone out signed, so the updater's same-publisher rule has never met a real certificate.
- **Windows 10.** The installer allows it, and nothing in the code needs Windows 11, but all the testing has been on Windows 11.
- **Slow computers.** The figures in [PERFORMANCE.md](PERFORMANCE.md) are from one desktop PC.

## Next

In no promised order:

- Pin a capture to the screen, floating above other windows
- A delayed capture, with a countdown
- Hold a key to keep a region square or 16:9 while selecting
- A focus tool that dims everything outside a box
- Open any image in the editor: a file, the clipboard, or one dropped on it
- Re-open a recent capture with its markup still editable
- A crop tool, a choice of arrow styles, and text with a background box
- HDR capture through Desktop Duplication
- Scrolling capture
- Signed releases

## macOS and Linux

Both apps were built in December 2026. The Mac's screen was locked throughout, with nobody at the keyboard. The Linux app was first run on a laptop where nothing could press keys or click, and later in a virtual machine worked with a mouse and keyboard. So what follows separates what was seen to work from what is only written.

### What was checked

On macOS (one Apple silicon MacBook):

- The tests, and Clippy with warnings as errors.
- A whole capture, driven by events handed to Prism's own windows: dragging a region, drawing, typing, undo, copy, save, Save As, live capture and copying text. The last time, over a stand-in picture in place of the screen.
- Settings, by using its controls and reading the settings file back.
- Packaging: one app for Apple silicon and Intel, signed ad hoc, and a disk image.

On Linux, in a virtual machine (Ubuntu 26.04), with mouse and key events sent through the X server:

- Xfce on X11, at normal scale and at 2×, with one monitor and with the screen split in two: the shortcuts, dragging a region (also across both monitors), clicking a window, drawing, typing, undo, copy, save, Save As, the whole screen, the last region, and copying text.
- Sway on Wayland, with two monitors, one at 2×: a region on each, drawing, typing, copy and paste into another Wayland app, save, Save As, the whole screen by clicking a monitor, and copying text. The shortcuts were bound in Sway's own settings, since it has no portal for them.
- GNOME 50 on Wayland, with the installed `.deb`, at 1× and 1.25×, and with two monitors: the dialog offering the five shortcuts and their being remembered, a region on each monitor, drawing, copy, save, Save As, the whole screen by clicking a monitor, the last region, copying text, and the tray icon and its menu. Also a new user's first capture: GNOME asks whether Prism may take screenshots, and Prism continues after a yes and offers to ask again after a no.
- GNOME 46 on Ubuntu 24.04 (Wayland), in a container on that machine, with the `.deb` built there: installing it, updating it from the build before and removing it, the whole welcome, GNOME's question about screenshots answered both ways, a region, drawing, copy, save, the whole screen, copying text, and the tray icon and its menu. That GNOME has no portal for shortcuts, so Settings lists commands to bind by hand.
- Settings: recording shortcuts, being told of one used twice or one that would get in the way of typing, and large text.
- Installing the `.deb` with its dependencies and removing it, the archive's `install.sh` both ways, and starting at sign-in after a real sign-in.
- The notification, with its thumbnail, and the one that says what to install when the desktop can't take screenshots.
- Quitting straight after a capture, which still saves it, and opening Settings after an upgrade has replaced the running program.

On Linux, earlier, on one laptop (Ubuntu 26.04, GNOME on Wayland, one monitor at 1.33 scale):

- The tests, and Clippy with warnings as errors.
- On Wayland, a scripted capture through the app's real event path: choosing a region, drawing, typing in Geist, undo and redo, copy (the picture stayed on the clipboard after Prism quit), save and Save As. Also `--screen`, `--last` and `--last-markup`.
- The X11 windows under XWayland, over a stand-in picture, since XWayland's screen can't be read: picking a window, drawing an arrow, save and Save As.
- The tray icon and its menu, a second start handing its command over, every page of Settings and the welcome, and the start-at-sign-in switch in a test profile.
- GNOME's dialog offering Prism's five shortcuts, for an installed copy.
- The archive's `install.sh`, installing and uninstalling in a pretend home.

### What hasn't been checked

- **A real key press or click on a Mac.** No shortcut has started a capture there, and nobody has dragged a region with a real mouse.
- **A capture of a desktop somebody was looking at, on macOS.** The Mac's screen was locked throughout, and nobody has walked through the Screen Recording prompt from the welcome.
- **More than one display on a Mac.** Each display gets its own overlay window there, and that has only run with one.
- **A shortcut bound by hand on Ubuntu 24.04's GNOME.** The commands work, but keys bound in GNOME's settings ran nothing at all in the test container, Prism's or any other.
- **GNOME as a whole session.** It ran in a window on the virtual machine's own desktop, not as the desktop someone had signed in to.
- **The Intel half of the Mac app**, Gatekeeper's first-open prompt, and the sign-in item.
- **KDE and Hyprland.** KDE has code of its own that has never run. Hyprland should behave as Sway does.
- **Real Linux hardware with several monitors.** Those in the virtual machine were made up.
- **Typing with an input method**, in the text tool.
- **Screen readers.** Settings and the welcome are native windows. The capture toolbar says nothing to VoiceOver or Orca.

### What they don't do yet

- Look for updates
- Import other screenshot apps' settings
- Keep settings beside a portable copy
- Tell a screen reader about the capture toolbar
- Live capture on Linux, which would be ScreenCast with PipeWire
- Keep a copied picture on the clipboard after Prism quits, on compositors such as Sway with no clipboard manager running
- Fit the toolbar on a monitor narrower than about 650 points, on any system
- An `.rpm` or an AppImage
- A Developer ID signature and notarization for the Mac app
- Go out in a release
