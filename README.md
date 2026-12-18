# eave-capture

Screenshots and screen recording for [eave](https://github.com/eaveshell/eave), the Hyprland status
bar. A frozen picker to choose what to take, a clipboard copy, and a notification to open, edit,
show or delete what you took.

```toml
# ~/.config/eave/config.toml
[[right]]
widget = "eaveshell/eave-capture"
dir = "~/Pictures/Screenshots"           # where screenshots go
recordings_dir = "~/Videos/Screencasts"  # where recordings go
clipboard = true                         # also copy screenshots to the clipboard
pointer = false                          # the pointer in screenshots
delay = 5                                # seconds the delayed screenshot counts down
open = "xdg-open {}"                     # opens a file; {} is the file
# reveal = "kitty yazi {}"               # shows a file; default: the file manager over D-Bus
# editor = "satty --filename {}"         # adds an Edit action to screenshot notifications
audio = "none"                           # none | mic | system
fps = 30                                 # recordings
max_height = 1080                        # recordings scale down to this; 0 never
hardware = false                         # encode with VA-API instead of x264
```

Every key is optional and the block shows the defaults. `editor` is off until set; without `reveal`,
Show in folder asks the file manager over D-Bus (FileManager1's ShowItems). The item is hidden while
idle, so it takes no room on the bar until something is counted down or recorded.

- **Screenshots:** an area, a window, the active window at once, the screen, or the screen after
  `delay` seconds, counted down in the item (click it, or run `screen-delayed` again, to cancel).
  Window shots are the window itself, so one covered by others comes out whole. They're saved as
  PNG, named `2026-12-17_14-03-09.png`, and copied to the clipboard, which the bar holds.
- **The picker:** the screen freezes and you choose on the frozen frame, so menus and tooltips stay
  and the picker is never in the shot. `S` drags an area, `W` clicks a window, `C` clicks a screen
  (or Enter). `V` turns video on, `P` shows or hides the pointer. Enter takes the current area or
  screen, Esc cancels.
- **Recording:** an area or the screen, to mp4. A 3-2-1 countdown in the item, then a red dot and
  the time recorded. Click the item or run `record-area` again to stop it, or to cancel it during
  the countdown. `audio` takes no sound, the microphone (the default source) or the system's (the
  default speakers' monitor); one source only, that's wf-recorder's limit. Recordings never replace
  an earlier file.
- **The notification:** the file as its picture. Clicking it opens the file (`open`); the actions
  are Edit (only with `editor` set; not on recordings), Show in folder and Delete.
- **In the dormer:** the same entries, and only the ones that make sense now: none without
  wf-recorder for recording, and while something's going on only the one that ends it: Cancel
  screenshot (`screen-delayed`) during its countdown, Cancel recording or Stop recording
  (`record-area`) during a recording's.

## Actions and keys

Run an action with `eave action capture <id>`. From a Hyprland bind, send eave the event
`eave-action capture <id>`, in Hyprland's Lua config:

```lua
-- screenshots and recording: eave-capture
hl.bind(mainMod .. " + F", hl.dsp.event("eave-action capture area"))
hl.bind(mainMod .. " + SHIFT + F", hl.dsp.event("eave-action capture active-window"))
hl.bind(mainMod .. " + R", hl.dsp.event("eave-action capture record-area")) -- stops it while recording
```

| Id | Does |
|---|---|
| `area` | opens the picker for a screenshot |
| `window` | opens the picker on windows: click one |
| `active-window` | shoots the focused window at once |
| `screen` | opens the picker on screens: click one |
| `screen-delayed` | shoots the screen after `delay` seconds; cancels it during the countdown |
| `record-area` | opens the picker with video on; cancels a recording's countdown, or stops it |
| `record-screen` | opens the picker on screens with video on |

## Needs

- **Hyprland 0.54 or later** for ext-image-copy-capture. Before that, wlr-screencopy is used.
- **`wf-recorder`** for recording. Without it the recording actions don't show.
- **Permissions:** if `ecosystem.enforce_permissions` is on, allow the bar and wf-recorder to
  screencopy. The first argument is a regex over the binary's path; eave-build installs the bar at
  `~/.local/bin/eave`:

  ```lua
  hl.permission(".*/\\.local/bin/eave", "screencopy", "allow")
  hl.permission("/usr/bin/wf-recorder", "screencopy", "allow")
  ```

  Hyprland applies permission changes only when it starts, not on a reload: restart it.

## Notes

- **Why wf-recorder:** recording runs in a process of its own, only while recording, rather than
  encoding inside the bar. The bar stays light, and a crash in the encoder can't take it down.
  Asahi has no hardware encoder, so the default is x264 on the CPU, and `fps` and `max_height` keep
  that sane. `hardware = true` uses VA-API.
- **P re-shoots:** toggling the pointer in the picker takes the shot again after the picker has
  closed, so a menu that was open may be gone.
- **One screen:** only the bar's own screen can be picked until eave has a bar per monitor.
- **No window recording yet:** record an area or the screen.
- **`{}`:** in `open`, `reveal` and `editor` it's the file, passed as one argument, so a name with
  spaces or quotes is safe. `"{}"` and `'{}'` work the same.

## What's here

| | |
|---|---|
| `crates/eave-grab` | the service: capturing outputs and windows, cropping, PNG files, the clipboard and wf-recorder. It doesn't depend on eave. |
| `plugins/capture` | the widget: the item, the picker, the countdown and the notifications |

## Building

The crate patches eave to a local checkout (`[patch.crates-io]` in Cargo.toml) until eave's picker
(D-138) is published.

```fish
cargo test --workspace
```

To try a change in a bar, point config.toml at the checkout: `widget = "~/code/eave-capture"`.
