# Roadmap

## Where it is

Prism is at version 1.3, for Windows 10 (1809 and later) and Windows 11. The [README](../README.md) lists what it does. In short:

- Region, window and screen capture, frozen or live, with a magnifier and colour picker
- Annotation in place, with undo and redo, smoothed freehand lines and a highlighter that snaps to words
- Copy, save, save as, and copying text out of a capture (OCR)
- The last region again, straight away or ready to mark up
- A Settings window with a shortcut recorder, a welcome on first start, and an importer for other screenshot apps' settings
- Replacing Snipping Tool on Win+Shift+S, Print Screen or both, and giving the keys back as they were
- An installer, a portable exe, and an updater that checks what it downloads
- Screen reader support in Settings, the welcome, the capture toolbar and the popups

## How it's checked

Automatically, on every push to `main` and every pull request (`.github/workflows/ci.yml`), on a clean Windows machine:

- The tests. `prism-core` covers the annotation model, rendering, smoothing, settings, file naming and the update feed. The Windows app covers shortcut parsing, the updater's checks, signatures, saving files (and where a capture goes when its folder can't be written to), what the uninstaller is told about Snipping Tool's keys, and what Settings and the capture toolbar tell a screen reader. One test opens Settings off screen and works it with a real UI Automation client, the way a screen reader does, and then reads it again from a separate process.
- Clippy, with warnings as errors.
- A build with the oldest Rust the project says it supports.
- The installer and the portable exe, built and kept from each run.
- Signing, with a throwaway certificate (see [SIGNING.md](SIGNING.md)).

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

## macOS

`prism-core` has no OS code and would carry over unchanged. A macOS host needs:

- capture through ScreenCaptureKit, which needs the Screen Recording permission
- an overlay NSWindow above everything, including the menu bar
- Vision for OCR
- NSPasteboard and a menu-bar item
