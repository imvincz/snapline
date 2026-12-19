# Snapline

A fast, tiny screen snipper for Windows: a replacement for the built-in Snipping Tool if you're tired of it lagging, hanging or crashing.

Press **Win+Shift+S** or **Print Screen**, drag, release. The snip is on your clipboard about 5 ms later, and a small editor opens where you can draw on it, add arrows, boxes, circles and text, blur anything sensitive, move or delete what you drew, then copy it again or save it.

- **Instant:** the screen freezes about 40 ms after the key press, even across two 4K monitors.
- **Lightweight:** one ~1 MB exe, no installer framework or runtime, and about 40 MB of RAM while idle.
- **Reliable:** if the fast GPU capture fails it falls back to GDI, and a small supervisor restarts the app within half a second if it ever crashes.
- **Yours to set up:** any number of snip shortcuts, your own screenshots folder, optional auto-save.
- **Keeps itself up to date:** new releases install themselves quietly, and a bad release rolls itself back.
- **Private:** no telemetry or accounts. The only network request is the update check to this repo's GitHub releases, and you can turn it off.

## Install

1. Download `snapline.exe` from [Releases](../../releases) (or build it, see below).
2. Run `snapline.exe --install`.

This copies it to `%LOCALAPPDATA%\Programs\Snapline`, adds it to the current user's startup apps and starts it. It doesn't need admin rights. A tray icon appears: click it to snip, or right-click it and choose **Settings**.

**Optional: remove Windows' Snipping Tool.** Snapline takes over Win+Shift+S and Print Screen while it runs, so you don't have to. If you want it gone anyway, run this in PowerShell (you can reinstall it later from the Microsoft Store):

```powershell
Get-AppxPackage Microsoft.ScreenSketch | Remove-AppxPackage
```

## Use

| In the selection overlay | |
|---|---|
| Drag | Select a region; it's copied when you release |
| Enter | Take the whole monitor under the cursor |
| Esc / right-click | Cancel |

| In the editor | |
|---|---|
| Tool icons, or **V** / **P** / **A** / **R** / **E** / **T** / **B** | Select, pen, arrow, rectangle, ellipse, text, blur |
| Fill icon, or **F** | Draw rectangles and ellipses filled instead of outlined (also flips the selected one) |
| Blur tool: drag over something | Pixelates and smears it beyond reading: names, emails, keys, faces |
| Text tool: click, then type | Add text. **Enter** starts a new line; **Esc** or a click elsewhere finishes. Click existing text to edit it |
| Select tool: click / drag | Select a drawing / move it. Picking a color recolors the selection |
| Double-click text (Select tool) | Edit it |
| **Delete** / **Backspace** | Delete the selected drawing |
| Color dots, or **1**–**7** | Choose a color |
| **Ctrl+Z** / **Ctrl+Y** | Undo / redo |
| **Ctrl+C** | Copy (with your drawings) |
| Save icon, or **Ctrl+S** | Save a PNG to your screenshots folder |
| Right-click Save, or **Ctrl+Shift+S** | Save as… (choose the name and place) |
| **Esc** | Deselect, or close when nothing is selected |

While the clipboard still holds the snip, it is updated automatically as you draw. If you copy something else in the meantime, Snapline leaves it alone.

Alt+PrtScn and Win+PrtScn keep their normal Windows behavior.

## Settings

Right-click the tray icon and choose **Settings** (or run `snapline --settings`):

- **Shortcuts:** add as many snip shortcuts as you like. Click **Add shortcut** and press the combination. Remove any with ×, or reset to Win+Shift+S and Print Screen. Letter, digit and other typing keys need Win, Ctrl or Alt held, so a shortcut can never stop you typing.
- **Save screenshots to:** the folder that Save and auto-save write to. The default is `Pictures\Screenshots`.
- **Auto-save every snip:** also write every snip to that folder as a PNG.
- **Start with Windows**, **Update automatically** and **Check for updates**.

Settings are stored in `%LOCALAPPDATA%\Snapline\settings.json`, which you can also edit by hand; Snapline reads it at startup:

```json
{
  "hotkeys": ["Win+Shift+S", "PrintScreen", "Ctrl+Alt+F9"],
  "save_dir": "D:\\Screenshots",
  "auto_save": false,
  "auto_update": true
}
```

Shortcut names: `Win`, `Ctrl`, `Alt`, `Shift` plus a key: `A`–`Z`, `0`–`9`, `F1`–`F24`, `PrintScreen`, `Pause`, `ScrollLock`, `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Up`/`Down`/`Left`/`Right`, `Space`, `Num0`–`Num9`, punctuation such as `/`, or `#XX` for any virtual-key code in hex.

## Updates

The installed copy checks this repo's [latest release](../../releases/latest) 20 seconds after it starts and every 6 hours after that. When there is a newer version, it:

1. downloads `snapline.exe` in the background and checks it against the release's `snapline.exe.sha256`;
2. waits until you're not snipping or editing, then swaps the exe and restarts, which takes under a second;
3. if the new version crashes three times within a minute, puts the previous exe back and skips that version.

You can turn this off with **Update automatically** in Settings (or `"auto_update": false`). A copy run from anywhere other than the install folder never updates itself.

## Command line

```
snapline              start (or take a snip if it's already running)
snapline --install    install for this user and start with Windows
snapline --uninstall  stop it and remove it from startup
snapline --snip       take a snip in the running instance
snapline --settings   open the settings window
snapline --exit       stop the running instance
```

Errors are logged to `%LOCALAPPDATA%\Snapline\snapline.log`. Set `SNAPLINE_TRACE=1` to also log timings.

## How it's fast

- **Capture on the GPU.** DXGI Desktop Duplication hands each monitor over as a GPU texture. Direct2D draws the frozen, dimmed screen straight into the overlay's swap chain, so the full-screen pixels never travel to the CPU. Only the region you select is read back.
- **Work up front.** The D3D device takes about 300 ms to create, so it's built at startup on a background thread, never while you wait.
- **No waiting on other apps.** Windows are shown without being activated and take focus afterwards, and focus goes straight from the overlay to the editor. Activation normally makes Windows wait for the previous app to respond.
- **A hook that can't stall.** Win+Shift+S is reserved by Explorer, so Snapline uses a low-level keyboard hook on its own thread that only posts a message and returns. Windows silently drops slow hooks, so it is also reinstalled every minute.
- **A cheap clipboard.** Snips are put on the clipboard as a plain `CF_DIB`, which every Windows app can paste, with no PNG encoding up front.
- **Edits at screen size.** Drawing happens on a screen-sized preview. The full-resolution image is only put together when you copy or save.

The slow path covers what the fast path can't: HDR or rotated displays, monitors on a second GPU, or a driver error. It captures with a CPU readback or GDI instead.

## Build

You need Rust (stable, 2024 edition) and the MSVC build tools.

```
cargo build --release
target\release\snapline.exe
```

`examples/e2e.rs` is an end-to-end test that drives the real app with synthetic input. It takes over your mouse and keyboard for a few seconds:

```
target\release\snapline.exe --worker      # in one terminal
cargo run --release --example e2e         # in another
```

## Releasing

Releases are cut from a clean `main` with the GitHub CLI (`gh`) signed in:

```powershell
.\release.ps1 0.2.0                          # notes generated from the commits
.\release.ps1 0.2.0 -Notes "New blur tool"   # or write your own
```

The script bumps the version in `Cargo.toml`, runs the tests, builds, then commits, tags `v0.2.0` and pushes. Finally it creates the GitHub release with `snapline.exe` and `snapline.exe.sha256`. Every installed copy picks the release up on its own within 6 hours.

## License

MIT
