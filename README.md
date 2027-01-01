<img src="assets/icon.png" width="64" height="64" alt="">

# Prism

A small, fast screenshot and annotation tool for Windows, macOS and Linux. Press the shortcut, drag a region or click a window, mark it up right there, and press Enter. On Windows and macOS nothing else needs to be installed. On Linux it uses GTK 4 and libadwaita, and Tesseract for copying text.

The macOS and Linux apps are new in version 1.4, and they've been tried far less than the Windows one. This page describes Prism on Windows; [On macOS and Linux](#on-macos-and-linux) says what's different there.

## What it does

- **Region, window or screen.** Drag to select, or click to take the window under the cursor. Resize with the handles, or nudge with the arrow keys (Ctrl+arrows resize). F takes the whole monitor and Ctrl+A every monitor.
- **Annotate in place.** Rectangle, ellipse, line, arrow, pen, highlighter, text, numbered steps, blur and pixelate. Eight colours with an optional fill, the scroll wheel for size, and Shift for straight lines and squares. Undo and redo, and the Select tool moves or deletes what you drew.
- **Smooth freehand lines.** A light mouse or a trackpad wobbles, and the pen and highlighter iron that out as you draw, without lagging behind the pointer. Pick Off, Light, Medium or Strong in Settings, under Capturing.
- **A highlighter that snaps.** Start a highlight on a word and it fits a neat box to each line you drag across, out to whole words. Click a word to mark just that word. Buttons and other things on the screen snap the same way. Start anywhere else and it draws freely, and holding Shift (a straight line) or Ctrl also keeps it from snapping.
- **Live or frozen.** By default the screen freezes the moment you press the shortcut. Turn on live capture in Settings and videos keep playing while you choose, with the shot taken as you let go.
- **The same region again.** Ctrl+Alt+O captures the region you captured last, straight away, so before-and-after shots line up. Ctrl+Alt+Shift+O opens it ready to mark up instead.
- **Copy text (OCR).** Ctrl+Print Screen, select, and the text is on the clipboard. Inside the editor, press O. This uses the OCR engine built into Windows, so there's nothing to download.
- **Magnifier and colour picker.** It shows a pixel-level zoom with coordinates and the colour under the cursor while you select. Press C to copy that colour as a hex value.
- **Copy, save or both.** Ctrl+C copies, Ctrl+S saves to your Screenshots folder, Ctrl+Shift+S asks where to save, and Enter does whichever one you choose in Settings. The clipboard gets a lossless PNG plus a standard bitmap.
- **Quiet confirmation.** A small card shows a thumbnail and fades away. Click it to show the file in Explorer.
- **A short welcome.** The first start asks which keys should open Prism and how you like to capture, in four quick pages. Run `prism.exe --welcome` to see it again.
- **Keeps itself up to date.** Prism looks for a new release shortly after it starts and once a day. A new version downloads in the background, then a popup offers to install it: one click, a second or two, and Prism is back on the new version. No browser, no installer to click through.
- **Says what's on screen to a screen reader.** Settings, the welcome, the capture toolbar and the popups describe themselves through UI Automation, which is what Narrator and NVDA read from, and their switches, choices, text boxes and buttons can be worked that way. That's checked with automated tests, one of them a reader in a separate process. Nobody has yet used Prism day to day through a screen reader, so expect rough edges, and drawing on a capture still takes a mouse.

## Keys

| Key | What it does |
|---|---|
| Ctrl+Alt+S, plus Win+Shift+S and Print Screen if you give them to Prism | Capture a region or a window |
| Shift+Print Screen | Capture the monitor under the cursor straight away |
| Ctrl+Print Screen | Copy text from a region |
| Ctrl+Alt+O | Capture the last region again, straight away |
| Ctrl+Alt+Shift+O | Open the last region again, ready to mark up |
| Enter / double-click | Copy, save or both: you choose in Settings, which can make Esc finish too |
| Hold Shift while letting go of a region | Finish straight away, without the toolbar. Choose the key, or turn it off, in Settings. |
| Drag outside the region | Choose a new region, with any tool |
| Shift+drag inside the region | Choose a new region within it, with the Select tool |
| Ctrl+C / Ctrl+S / Ctrl+Shift+S | Copy / save / save as |
| V R E L A D H T N B X | Select, Rectangle, Ellipse, Line, Arrow, Draw, Highlighter, Text, Numbered step, Blur, Pixelate. Change the letters in Settings, under Shortcuts. |
| 1–8 | Pick a colour |
| Scroll wheel | Change the size |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Delete | Delete the selected shape |
| Shift or Ctrl while highlighting | Don't snap to words: Shift draws a straight line, Ctrl a free one |
| Right-click | Choose again before you draw; cancel while choosing |
| Esc | Finish typing, then close |

Change the shortcuts in Settings (right-click the tray icon, then Settings…): click one and press the keys you want.

**Replacing Snipping Tool.** Windows 11 gives Win+Shift+S and Print Screen to Snipping Tool. Prism can have either or both: the welcome asks on first start, and each has its own switch in Settings, under Shortcuts. Nothing in Windows changes until you turn one on. Print Screen is switched with the setting Windows itself provides. For Win+Shift+S, the app tells Explorer to leave its Win+S shortcuts alone (the `DisabledHotkeys` value) and registers the key itself, which works over apps running as administrator too. Explorer reads that value when it starts, so until you next sign in, a keyboard hook catches Win+Shift+S instead: it keeps no record of what you type, and Windows doesn't pass it keys from administrator windows. Windows turns Win+S off along with Win+Shift+S, so Prism opens Search for it, unless you turn **Win+S opens Windows Search** off.

Prism notes how Windows was set before it changes anything, and writes that note to its settings file first: if the note can't be saved, Windows' settings are left alone. Turn a key off, or uninstall Prism, and its setting goes back to what the note says, not to Windows' default. If Windows won't let it be put back when you turn it off, Prism keeps the note, says so in Settings, and tries again each time it starts. There are two cases with no note to go by, and in both the keys go back to Windows' defaults instead: the keys were taken in version 1.2.0 or earlier, which didn't keep one, or the note can't be made out when you uninstall. The portable exe has no uninstaller, so turn both keys off before you delete it, or run it once with `--restore-keys`. If it's already gone, turn **Use the Print screen key to open screen capture** back on in Windows Settings, under Accessibility, Keyboard. Then take the letter S out of the `DisabledHotkeys` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced`, and sign out and back in.

## On macOS and Linux

Both apps share the capture itself with Windows: choosing a region, the toolbar, every drawing tool, the magnifier, undo and redo. So the keys inside a capture are the ones in the table above, with Command in place of Ctrl on a Mac. Around that, each is its own native app: a menu-bar item and AppKit windows on macOS, a tray icon and GTK windows on Linux.

| | macOS | Linux |
|---|---|---|
| Runs on | macOS 14 or later, Apple silicon and Intel | X11 and Wayland, with GTK 4.12 and libadwaita 1.5 or later |
| Capture a region or a window | ⇧⌘2 | Ctrl+Alt+S |
| Capture the screen under the pointer | ⇧⌘1 | Ctrl+Alt+Shift+S. Wayland doesn't say where the pointer is, so with several monitors you click the one you want. |
| Copy text from a region | ⌃⌥T | Ctrl+Alt+Shift+T |
| The last region again / ready to mark up | ⌃⌥O / ⌃⌥⇧O | Ctrl+Alt+O / Ctrl+Alt+Shift+O |
| Taking the screen | ScreenCaptureKit. macOS asks once for the Screen Recording permission, and the welcome takes you to it. | Straight from the X server on X11. On Wayland, through the desktop's screenshot portal. GNOME asks once whether Prism may use it. It took about 0.6 s on GNOME and 0.3 s on Sway. |
| Clicking a window to take it | Yes | On X11. Wayland doesn't tell an app where other windows are, so a click takes the monitor. |
| The mouse pointer in a capture | Yes | On X11. Wayland's screenshots leave it out. |
| Live capture | Yes | Not yet: the screen is always frozen |
| Copy text (OCR) | Built in, through Vision. The first read after installing or updating Prism took up to 26 s on the Mac it was measured on, while macOS got its model ready, and about a third of a second after that. | Needs Tesseract (`tesseract-ocr`) installed. Without it, Prism says so and gives the command. |
| Shortcuts | Work everywhere | Work everywhere on X11. On Wayland they go through the desktop's global shortcuts portal, which GNOME offers only to an installed copy, and it asks you to confirm them once. Ubuntu 24.04's GNOME (46) has no such portal. There, and for a copy run from a folder, Settings shows the commands to bind by hand instead. |
| Where it sits | The menu bar. ⌘Q and ⌘W close Settings and leave Prism running; Quit is in the menu-bar menu. | The tray. GNOME needs the AppIndicator extension for that, which Ubuntu turns on. |
| Settings are kept in | `~/Library/Application Support/Prism` | `~/.config/prism` |

Not there on either yet: the update check, the importer for other screenshot apps' settings, a portable copy that keeps its settings beside itself, and anything said to a screen reader by the capture toolbar. Replace Snipping Tool is a Windows matter and has no counterpart.

Neither has been used day to day by anyone yet. The Linux app has been worked with a mouse and keyboard on Xfce (X11), and on GNOME and Sway (Wayland), in a virtual machine. The macOS app has been checked by tests and scripted captures, and tried by hand once, on one Apple silicon MacBook. [docs/ROADMAP.md](docs/ROADMAP.md) lists what was checked and what wasn't.

## Install

### Windows

Download **Prism-<version>-Setup.exe** from [Releases](https://github.com/Beroris/prism/releases/latest) and run it. It installs for you only, so it doesn't ask for admin rights, and adds Prism to the Start menu. Uninstall it from Settings → Apps like any other app; that also puts Print Screen and Win+Shift+S back as they were before Prism took them.

Releases aren't code-signed yet, so the first time, Windows may say "Windows protected your PC". Choose **More info**, then **Run anyway**. [docs/SIGNING.md](docs/SIGNING.md) has the reason and the plan.

To run Prism without installing, download **Prism-<version>-Portable.exe** instead. Run it from anywhere, a USB stick included. It keeps its settings in a "Prism settings" folder beside itself rather than in your profile.

From a clone of this repo, these build and install it for you only:

```
pwsh scripts/install-windows.ps1              # installs, adds a Start menu entry, starts it
pwsh scripts/install-windows.ps1 -Uninstall   # removes it (add -Purge to delete settings too)
```

### macOS and Linux

Both are on the [Releases](https://github.com/Beroris/prism/releases/latest) page too.

**macOS 14 or later.** Download **Prism-<version>.dmg**, open it, and drag Prism to Applications. It isn't signed with a Developer ID, so the first time, macOS says it can't check it. Open it once, then go to System Settings, under Privacy & Security, and choose **Open Anyway**. macOS then asks you to allow Screen Recording, which Prism needs to see the screen. If Prism is switched on there and still can't capture, which can happen if you had a copy signed differently before, remove it from the list with the minus button and allow it again. Prism lives in the menu bar, with no Dock icon.

**Ubuntu 24.04 or later, and systems like it.** Download **prism_<version>_amd64.deb**, then:

```sh
sudo apt install ./prism_<version>_amd64.deb
```

**Other 64-bit Linux**, with GTK 4.12, libadwaita 1.5 and glibc 2.39 or later. Unpack **prism-<version>-linux-x86_64.tar.gz** and run `./install.sh`, which puts Prism in `~/.local` without root. `./install.sh --uninstall` takes it out again and leaves your settings.

From a clone of this repo ([Build](#build) has what you need first):

```sh
sh scripts/package-macos.sh   # dist/Prism.app, and dist/Prism-<version>-test.dmg
sh scripts/package-linux.sh   # dist/: the .deb and the .tar.gz
```

An app you build on your own Mac opens like any other. The disk image's name ends in `-test` because the app isn't signed with [the release's certificate](docs/SIGNING.md#on-the-mac). The Linux program is built against the C library of the machine it's built on, so build it on the oldest distribution you want it to run on.

## Running it from other tools

Starting the exe again hands the command to the copy that's already running, which then opens the overlay in about 70 ms (measured on 2026-11-07, on version 0.1: see [docs/PERFORMANCE.md](docs/PERFORMANCE.md)). That makes it easy to trigger from a launcher, a Stream Deck or a desktop shortcut:

```
prism.exe --region   # also the default with no argument
prism.exe --screen
prism.exe --text
prism.exe --welcome  # the first-start welcome, again
prism.exe --update   # install a downloaded update, or look for one
prism.exe --quit
prism.exe --restore-keys   # close Prism and give Print Screen and Win+Shift+S back to Windows, as they were
```

On macOS the program is `Prism.app/Contents/MacOS/Prism`, and on Linux it's `prism`. Both take `--region`, `--screen`, `--text`, `--last`, `--last-markup`, `--settings`, `--welcome`, `--quit`, `--version` and `--help`, and neither has `--update` or `--restore-keys`.

## Resource use

On Windows. Measured on one desktop PC, on Windows 11 with a 2560×1440 monitor. [docs/PERFORMANCE.md](docs/PERFORMANCE.md) says what was measured, when, and on which version.

| | |
|---|---|
| Download | A 2.8 MB installer, or a 2.4 MB portable exe. No runtime needed |
| Idle memory | 1.9 MB private and 13 MB working set after starting. 3.1 MB and 19 MB once it has looked for an update |
| Idle CPU | 0 ms over 10 s |
| Shortcut to overlay on screen | 50 ms, of which screen capture is 27 ms (measured on an early version) |

## Build

You need Rust 1.88 or newer.

On Windows:

```sh
cargo build --release -p prism-windows        # target/release/prism.exe
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
pwsh scripts/package-windows.ps1             # dist/: the installer and the portable exe (needs Inno Setup 6)
```

On macOS, with the Xcode command line tools:

```sh
cargo build --release -p prism-macos          # target/release/prism-macos
cargo test -p prism-core -p prism-overlay -p prism-macos
cargo clippy -p prism-macos --all-targets -- -D warnings
sh scripts/package-macos.sh                   # dist/Prism.app and dist/Prism-<version>-test.dmg
```

The packaged app is one binary for Apple silicon and Intel if both targets are installed (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`), and for your Mac's own processor if not.

On Linux, with the development packages of GTK 4, libadwaita and xkbcommon:

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libxkbcommon-dev
cargo build --release -p prism-linux          # target/release/prism-linux
cargo test -p prism-core -p prism-overlay -p prism-linux
cargo clippy -p prism-linux --all-targets -- -D warnings
sh scripts/package-linux.sh                   # dist/: the .deb and the .tar.gz
```

`--workspace` is for Windows, where the macOS and Linux apps build as empty programs so that everything is checked in one go. On macOS and Linux, name the packages as above: the Windows app builds only on Windows.

GitHub runs the same on every push to `main` and every pull request, on clean Windows, macOS and Linux machines, and keeps what each one packaged (`.github/workflows/ci.yml`). Nothing is released from there.

To regenerate the icon, run `cargo run -p prism-core --example make_ico`.

## Layout

| Path | What |
|---|---|
| `crates/prism-core` | Platform-neutral: annotation model with undo, rendering (tiny-skia), stroke smoothing, blur, pixelate, PNG, settings, file naming. No OS calls. |
| `crates/prism-overlay` | The capture overlay, also platform-neutral: choosing a region or window, the toolbar, drawing on the capture, the magnifier, and what a screen reader is told. Drawn in software; the app supplies a window, the screen's pixels and text. |
| `platforms/windows` | The Windows app: Win32 + GDI. Tray, hotkeys, capture, the overlay's window, Settings, clipboard, Windows OCR, toast. |
| `platforms/macos` | The macOS app: AppKit. Menu-bar item, shortcuts, capture through ScreenCaptureKit, the overlay's window on each display, Settings, clipboard, Vision OCR, toast. |
| `platforms/linux` | The Linux app, for X11 and Wayland. Tray icon, shortcuts, capture, the overlay's windows, Settings in GTK 4 and libadwaita, clipboard, OCR through Tesseract, notifications. |
| `installer` | The Windows setup wizard (Inno Setup), built by `scripts/package-windows.ps1`. |
| `scripts` | Packaging for each system, and the Windows install from source. |
| `.github/workflows` | What GitHub builds and checks on every push to `main` and every pull request. |
| `docs` | [Performance](docs/PERFORMANCE.md), [signing releases](docs/SIGNING.md) and the [roadmap](docs/ROADMAP.md), which also says what hasn't been tested. |
| `assets/fonts` | Geist, the interface font, built into the program (SIL Open Font License; see `Geist-LICENSE.txt`). |

## Privacy

The only network access of its own is the update check. Prism asks GitHub for its latest release, and if it's newer, downloads it from GitHub and checks it against the size and SHA-256 GitHub lists, before it's offered and again before it's run. Once releases are signed, an update will have to be signed by the same publisher too (the same name, under the same certificate authority), and to check that, Windows may fetch a certificate it's missing. Nothing about you or your captures is sent. You can turn the check off in Settings, under General. On Windows, "Report a problem", on the same page, opens a form on GitHub in your browser when you choose it: the address has Prism's version and Windows' in it, and nothing is posted until you press Submit there. There's no account and no telemetry. The macOS and Linux apps have no update check, so they don't use the network at all.

Settings are in `%APPDATA%\Prism\settings.json`, or in the "Prism settings" folder beside the portable exe. On macOS they're in `~/Library/Application Support/Prism`, and on Linux in `~/.config/prism`. Captures go only where you save or copy them. If one can't be saved there, Prism puts it in your Screenshots folder instead, or failing that in an "Unsaved captures" folder beside its settings, and tells you where. If something inside Prism goes wrong, it tries to write what happened, where in its code, and which version to `crash.txt` beside the settings (if that folder can't be written to, nothing is recorded). That file stays on your computer: attach it to a bug report if you'd like to.

## Support

Prism is free. If it saves you time, you can [support me on Ko-fi](https://ko-fi.com/beroris).

## License

GPL-3.0. See [LICENSE](LICENSE). The Geist font in `assets/fonts` keeps its own SIL Open Font License.
