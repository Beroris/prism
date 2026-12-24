# Performance

Everything here was measured on one machine: an AMD Ryzen 5 5600X with 16 GB of RAM, running Windows 11 Pro 10.0.26200 on a single 2560×1440 monitor. The build is the release build (`lto = "fat"`, static CRT). The figures describe this machine only, not a guarantee for others.

The figures come from two days, and each table says which.

## Measured on 2026-11-30, on version 1.3.0

| Measurement | Result | How |
|---|---:|---|
| Installer | 2.75 MB | `dist/Prism-<version>-Setup.exe`, 2,886,578 bytes |
| Exe, which is also the portable download | 2.33 MB | `target/release/prism.exe`, 2,438,656 bytes |
| Idle private memory, just started | 1.9 MB | `Get-Process` 1.5 s after starting with `--background`, in the tray |
| Idle working set, just started | 12.9 MB | same |
| Idle private memory, settled | 3.1 MB | 17.5 s after starting, once it had looked for an update |
| Idle working set, settled | 19.1 MB | same |
| CPU in the 10 s that included the update check | 16 to 31 ms | `TotalProcessorTime` delta, from 7.5 s to 17.5 s after starting |
| Idle CPU, settled | 0 ms in 10 s | the 1.2.0 release, minutes after starting. Nothing added since runs while idle |
| Handles and threads, settled | 314 and 9 | `Get-Process` |

The settled memory is within 0.1 MB of the 1.2.0 release's, measured the same way on the same day: 3.1 MB private and 19.0 MB working set.

Between the two pairs of figures, eight seconds after starting, Prism looks for an update. That loads Windows' networking libraries, and they stay loaded. It wasn't measured with **Check for updates** turned off.

About 270 KB of the exe is the Geist font, in three weights.

### Loaded only when needed

Two parts of Windows are loaded the first time they're called and not before, so sitting in the tray doesn't pay for them:

- UI Automation, once a screen reader or a similar tool asks about one of Prism's windows.
- Signature checking, when an update has come down, and again when it's about to be installed.

Checked on the running app: neither `uiautomationcore.dll` nor `wintrust.dll` was loaded while it sat idle.

## Measured on 2026-11-07, on version 0.1, and not repeated since

These need the overlay opened over the whole screen and timed, which hasn't been done again. The overlay has gained features since, so treat them as a guide.

| Measurement | Result | How |
|---|---:|---|
| Screen capture (BitBlt of the virtual desktop) | 25–27 ms | `PRISM_LOG` timing |
| Shortcut to overlay shown | 50–52 ms | same; includes the capture, the dimmed copy and the first frame |
| `--region` from a second process to overlay window | 72 ms | test harness, includes starting the forwarding process |
| Private memory while the overlay is open | 58.5 MB | about four full-screen buffers at 2560×1440, 14.7 MB each |
| Private memory after closing | 2.1 MB | 4.5 s after the save, once the toast had gone |
| OCR of 1280×720 of screen text | 260 ms | `--selftest-ocr`, debug build |
| Offscreen render of a full annotated frame | 60–90 ms | `--selftest-render`, debug build, cold start |

## Where the overlay's memory goes

The overlay holds two pictures the size of the virtual desktop: the capture, and the frame it draws and sends to the screen. A third, the capture with the finished shapes on it, is made when the first shape is drawn. On a 4K monitor each is 32 MB. All of them are freed when the overlay closes.

The dimmed screen isn't kept. It's worked out where it's needed, as a frame is drawn. Each frame draws only what differs from the last one (see `platforms/windows/src/damage.rs`).

## Measuring it again

`platforms/windows/examples/measure.rs` works a built Prism from the outside: it presses the shortcut, moves the mouse and watches the screen. One build of it times any version alike. It takes over the desktop and replaces the settings of the portable copy it's given, so run it in a test machine. `crates/prism-core/examples/timings.rs` times the slow work on its own.

## Not measured

- Two or more monitors, and monitors with different scale factors.
- HDR displays. GDI capture of HDR desktops is known to look washed out; Desktop Duplication would fix that.
- Low-end hardware.
- Live capture, where the screen keeps running while a region is chosen.
- The overlay's timings and memory on the current version (see above).
