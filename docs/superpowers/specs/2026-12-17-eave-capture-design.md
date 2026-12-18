# eave-capture: screenshots and screen recording

Status: agreed in conversation, 2026-12-17. Research notes behind it: Hyprland 0.57.2 on the
user's M1 Pro (Asahi), measured locally.

## What it is

A third-party plugin repository, `eaveshell/eave-capture`, like eave-notifications: a service
crate (`eave-grab`) and a widget (`capture`, crate `eave-capture`). It needs one new primitive in
eave itself: the **picker**, a full-screen selection the host draws.

## The picker (eave host, new eave-api primitive)

- A widget asks for it with `Effect::pick(Pick)`. The host shows it on the bar's own surface,
  grown to the screen like a dialog, on the bar's output, with the keyboard taken (`Exclusive`).
- **Frozen:** the plugin captures every output first and hands the frames in. The host draws the
  bar output's frame full screen, so menus and tooltips stay and the picker is never in the shot.
- **Modes**, switched by keys: `S` area (drag), `W` window (click; snaps to Hyprland's windows on
  that output's visible workspaces, topmost first), `C` screen (click or Enter). `V` toggles
  video, `P` toggles the pointer. Enter takes the current area or screen, Esc cancels.
- **Answer:** `on_pick(Option<Choice>)` with the mode's result in output-local logical pixels, or a
  window address, plus the `video` and `pointer` flags as they were left. `None` means cancelled.
  It is sent once the picker is off the screen.
- Plugins describe, the host draws: veil, selection outline, size readout and a small toolbar
  island (mode switcher, video and pointer toggles, keycaps) in the theme's palette and springs.
  No new colors.
- Limitation, written down: only the bar's output can be picked until there is one bar per
  monitor.

## Screenshots

- Area, window (picked, or the active one at once), screen. Window shots are the real window
  (Hyprland draws it offscreen), so covered windows come out whole.
- Saved as PNG (`png` crate, `Compression::Fast`) to `dir`, named `%Y-%m-%d_%H-%M-%S.png`, and
  copied to the clipboard (held by the bar, through data-control) unless `clipboard = false`.
- Pointer left out unless `pointer = true` or toggled in the picker.
- A delayed screen shot (`delay` seconds, default 5) from the dormer, counted down in the item.
- Then a notification with the file as its picture: clicking opens it; actions Edit (only with
  `editor` set), Show in folder, Delete.

## Recording

- Area or screen, to mp4 in `recordings_dir`, through `wf-recorder` run as a child process only
  while recording, stopped with SIGINT. CPU x264 by default (Asahi has no hardware encoder);
  `hardware = true` uses VAAPI. `fps` (default 30) and `max_height` (default 1080: taller
  recordings are scaled down, 0 never) keep the CPU cost sane.
- Audio: `none` (default), `mic` (default source) or `system` (the default sink's monitor), one
  source only: that's wf-recorder's limit.
- 3-2-1 countdown in the item, then a red dot (`Tone::Critical`) and the elapsed time in the
  item. A click on it, or `record-area` again, stops it (or cancels it during the countdown). Then the same notification as a
  screenshot, without Edit.
- No pause in v1. gpu-screen-recorder (pause, mixed audio) is a later second backend.

## Entry points

Action ids for the dormer and `eave action capture <id>` (from a Hyprland bind, the event
`eave-action capture <id>`): `area`, `window`, `active-window`, `screen`, `screen-delayed`,
`record-area`, `record-screen`. Only what can be done now is listed: no recording actions without
`wf-recorder`, and while something's going on only the action that ends it. `record-area` toggles:
during a recording's countdown it's Cancel recording, while recording Stop recording.
`screen-delayed` during its countdown is Cancel screenshot.

## Configuration

```toml
[[right]]
widget = "eaveshell/eave-capture"
dir = "~/Pictures/Screenshots"            # default
recordings_dir = "~/Videos/Screencasts"   # default
clipboard = true
pointer = false
delay = 5
open = "xdg-open {}"                      # {} is the file
reveal = "…"                              # default: org.freedesktop.FileManager1.ShowItems
editor = "satty --filename {}"            # optional
audio = "none"                            # none | mic | system
fps = 30
max_height = 1080
hardware = false
```

The item is hidden while idle, so the entry takes no room on the bar until something is counted
down or recorded.

## Replacing the user's shortcuts

In `~/.dotfiles/hyprland/.config/hypr/hyprland.lua`, lines 386–392 become:

```lua
-- screenshots and recording: eave-capture
hl.bind(mainMod .. " + F", hl.dsp.event("eave-action capture area"))
hl.bind(mainMod .. " + SHIFT + F", hl.dsp.event("eave-action capture active-window"))
hl.bind(mainMod .. " + R", hl.dsp.event("eave-action capture record-area")) -- stops it while recording
```

Super+Shift+R goes. The `screenshot` and `screenrec` scripts leave the dotfiles (perch), and
hyprshot and slurp can be uninstalled if nothing else uses them. The user's entry sets
`dir = "~/media/screenshots"`, `recordings_dir = "~/media/screenrecordings"` and
`reveal = "kitty -o confirm_os_window_close=0 yazi {}"`; imv and mpv stay as the default apps for
images and video.

## Later

OCR, GIF, window recording, click highlighting, rounded corners and shadow on window shots, an
editor of our own, pause and mixed audio (gpu-screen-recorder), picking on every monitor.
