# eave-capture: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A new plugin repository, `eaveshell/eave-capture`, for screenshots and screen recording in eave, then the user's Hyprland shortcuts moved onto it.

**Architecture:** A service crate, `eave-grab`, captures outputs (ext-image-copy-capture over shared memory, wlr-screencopy as fallback) and windows (hyprland-toplevel-export) on its own pure-Rust Wayland connection, crops, writes PNGs, holds the clipboard and runs `wf-recorder`. The widget, `capture`, is a state machine over it: it captures frozen frames, asks the host's picker (`Effect::pick`, the picker plan), saves, notifies over the bus, and shows a countdown and a recording indicator in its otherwise hidden item.

**Tech Stack:** Rust 2024; eave-api (with `pick`), eave-hyprland, eave-dbus (zbus), eave-pulse; wayland-client + wayland-protocols (`staging`) + wayland-protocols-wlr + wayland-scanner (hyprland protocols); `png` 0.18; `wl-clipboard-rs` 0.9 (default features); `chrono` (already in bars through the clock); `rustix` (signals); `wf-recorder` at runtime.

**Spec:** `docs/superpowers/specs/2026-12-17-eave-capture-design.md` in the eave repo. Depends on `docs/superpowers/plans/2026-12-17-picker.md` being merged.

## Global Constraints

- New repo at `~/code/eaveshell/eave-capture`, laid out like eave-notifications (workspace, `eave-collection.toml`, `crates/eave-grab`, `plugins/capture` with `eave-plugin.toml` `name = "capture"`, `api = "0.1"`, MIT, CI copied from eave-notifications). Use a worktree per feature once `main` has its first commit (fran:git-workflow). Pushing and creating the GitHub repo wait for the user.
- Until eave-api with `pick` is on crates.io, the workspace patches it to the local checkout: `[patch.crates-io] eave-api = { path = "../eave/crates/eave-api" }` (and eave-hyprland), with a comment saying it goes at release.
- Every dependency has a comment saying why, `default-features = false` where it builds.
- No I/O in `update`; captures, encoding and files run on tokio's blocking pool.
- No libwayshot, no ffmpeg libraries, no GStreamer, no PipeWire bindings in the bar.
- File names `%Y-%m-%d_%H-%M-%S.png` / `.mp4`, local time. Defaults: `dir = "~/Pictures/Screenshots"`, `recordings_dir = "~/Videos/Screencasts"`, `clipboard = true`, `pointer = false`, `delay = 5`, `open = "xdg-open {}"`, `audio = "none"`, `fps = 30`, `max_height = 1080`, `hardware = false`.
- Action ids, exactly: `area`, `window`, `active-window`, `screen`, `screen-delayed`, `record-area`, `record-screen`, `stop`.
- Notification: app name `Screenshot` / `Screen recording`, summary `Screenshot saved` / `Recording saved`, body the file name, `image-path` the file (screenshots), default action opens; actions `edit` "Edit" (screenshots, only with `editor`), `folder` "Show in folder", `delete` "Delete".
- Don't judge the look yourself; ask the user to try it.

## Review Focus

1. **No capture protocol** (older compositor, or `enforce_permissions` denying eave): a notification says capturing isn't possible and why; nothing panics, the widget stays usable. Test in Task 2.
2. **Fractional scale** (1.6, 1.75) and **rotated outputs:** crops round outward to whole physical pixels inside the frame, and rotated frames come out upright. Tests in Tasks 2 and 3.
3. **`wf-recorder` missing or failing to start:** recording actions aren't offered; invoked by keybind anyway, a notification says it's missing; a start failure leaves the item hidden. Test in Task 6.
4. **The bar restarts or the config reloads while recording:** the child gets SIGINT, not SIGKILL, so the mp4 is finished. Test in Task 4.
5. **Directory missing or not writable:** it's created; when that fails, a notification says where and why, and the clipboard copy still happens. Test in Task 5.

---

### Task 1: The repository

**Files:**
- Create: `Cargo.toml`, `eave-collection.toml`, `LICENSE`, `README.md` (stub: what it is, the config entry), `.gitignore` (`/target`, `.worktrees/`), `.github/workflows/ci.yml`, `crates/eave-grab/{Cargo.toml,src/lib.rs}`, `plugins/capture/{Cargo.toml,eave-plugin.toml,src/lib.rs}`

- [ ] **Step 1:** `git init` in `~/code/eaveshell/eave-capture`; write the files, the plugin a `Widget` with `Config` (all keys of the spec, `deny_unknown_fields`, defaults above) and `Item::hidden()`.
- [ ] **Step 2: Failing test** `the_config_reads_with_and_without_keys` in `plugins/capture`: `toml::from_str::<Config>("")` gives the defaults; the user's own entry (`dir`, `recordings_dir`, `reveal`) reads; an unknown key fails.
- [ ] **Step 3:** Make it pass; `cargo test --workspace` → PASS; `cargo clippy --workspace --all-targets` clean.
- [ ] **Step 4:** Commit `chore: eave-capture, empty`.

### Task 2: Capturing outputs

**Files:**
- Create: `crates/eave-grab/src/image.rs`, `crates/eave-grab/src/screencopy.rs`
- Modify: `crates/eave-grab/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub struct Image { pub width: u32, pub height: u32, pub rgba: Vec<u8> }` (upright, straight alpha).
  - `pub struct Shot { pub output: String, pub x: i32, pub y: i32, pub scale: f32, pub image: Image }` — `x`/`y` the output's logical position.
  - `pub fn upright(format: Format, transform: Transform, width: u32, height: u32, stride: u32, bytes: &[u8]) -> Image` for `Format::{Argb8888, Xrgb8888, Abgr8888, Xbgr8888}` (little-endian, as wl_shm) and the eight `wl_output` transforms.
  - `pub async fn outputs(pointer: bool) -> Result<Vec<Shot>, Error>`: every output, ext-image-copy-capture with an output source over shm; falls back to `zwlr_screencopy_manager_v1` when the ext globals are missing.
  - `pub enum Error { Unsupported, Denied, Wayland(String) }` with `Display` in plain words ("This compositor offers no screen capture", …).
- Its own `wayland-client` connection on a blocking thread, opened per capture and dropped after.

- [ ] **Step 1: Failing tests** in `image.rs`: `xrgb_becomes_opaque_rgba`, `argb_keeps_its_alpha`, `a_stride_wider_than_the_row_is_skipped`, `a_quarter_turn_comes_out_upright` (2×1 → 1×2 with pixels in the right order, for transforms 1 and 3), `flipped_comes_out_mirrored_back`.
- [ ] **Step 2:** `cargo test -p eave-grab` → FAIL.
- [ ] **Step 3:** Implement `upright`, then `screencopy.rs`. Add `#[ignore]` test `captures_every_output_on_a_live_session` asserting one `Shot` per `eave_hyprland` monitor with `image.width == monitor.width` (unrotated case).
- [ ] **Step 4:** `cargo test -p eave-grab` → PASS; `cargo test -p eave-grab -- --ignored` in the user's session → PASS.
- [ ] **Step 5:** Commit `feat(grab): capture every output`.

### Task 3: Windows, crops and PNGs

**Files:**
- Create: `crates/eave-grab/src/window.rs`, `crates/eave-grab/protocols/hyprland-toplevel-export-v1.xml` (from hyprland-protocols, with its licence header), `crates/eave-grab/src/save.rs`
- Modify: `crates/eave-grab/src/image.rs`, `lib.rs`

**Interfaces:**
- Consumes: `Image`, `Shot`, `Error` (Task 2); `eave_api::pick::Rect`.
- Produces:
  - `pub async fn window(address: &str, pointer: bool) -> Result<Image, Error>` — `capture_toplevel` with the address's handle (the address parsed as hex, its low 32 bits).
  - `pub fn crop(shot: &Shot, rect: Rect) -> Option<Image>` — logical rect × scale; floor the origin, ceil the far edges, clamp to the image; `None` when empty.
  - `pub fn png(image: &Image) -> Vec<u8>` — `png` crate, `Compression::Fast`.
  - `pub fn file_name(at: chrono::DateTime<chrono::Local>, extension: &str) -> String`
  - `pub fn expand(path: &str) -> PathBuf` (`~` → `$HOME`).
  - `pub fn save(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf>` — creates `dir`.

- [ ] **Step 1: Failing tests:** `a_crop_at_fractional_scale_rounds_outward` (scale 1.6, rect (10.3, 20.1, 100, 50) on a 2419×1571 image → x 16, y 32, width 161, height 81), `a_crop_past_the_edge_is_clamped`, `an_empty_crop_is_none`, `a_png_round_trips` (decode with the `png` crate's decoder), `names_are_local_time_to_the_second` (`2026-12-17_21-05-09.png`), `tilde_expands_to_home`, `save_creates_the_directory`, `the_address_becomes_its_handle` (`"0x5d1f2a0"` → `0x05d1f2a0`).
- [ ] **Step 2:** `cargo test -p eave-grab` → FAIL.
- [ ] **Step 3:** Implement. `#[ignore]` live test `captures_the_active_window`.
- [ ] **Step 4:** Tests → PASS (live one in the user's session).
- [ ] **Step 5:** Commit `feat(grab): windows, crops and PNG files`.

### Task 4: Clipboard and the recorder

**Files:**
- Create: `crates/eave-grab/src/clipboard.rs`, `crates/eave-grab/src/record.rs`

**Interfaces:**
- Produces:
  - `pub fn copy_png(bytes: Vec<u8>) -> Result<(), Error>` — wl-clipboard-rs, `MimeType::Specific("image/png")`, served on its own thread until replaced.
  - `pub struct Options { pub area: Area, pub pointer: bool, pub audio: Option<String>, pub fps: u32, pub max_height: u32, pub hardware: bool }` with `pub enum Area { Output(String), Region { x: i32, y: i32, width: u32, height: u32 } }` (global logical, for `-g "x,y wxh"`).
  - `pub fn arguments(options: &Options, file: &Path) -> Vec<String>` — `-g`/`-o`, `-f file`, `-r fps`, `--audio=DEVICE` when set, `-c h264_vaapi -d /dev/dri/renderD128` when `hardware`, else `-c libx264 -p preset=ultrafast -p crf=23`; `-F scale=-2:{max_height}` only when the area's physical height exceeds a nonzero `max_height` (`arguments` takes the physical height as a parameter, `physical_height: u32`); no `--no-damage` (static screens should stay cheap).
  - `pub fn available() -> bool` — `wf-recorder` on `PATH`.
  - `pub struct Recording` — `Recording::start(options: &Options, physical_height: u32, file: PathBuf) -> io::Result<Recording>`, `pub async fn stop(self) -> io::Result<PathBuf>` (SIGINT, wait), and `Drop` sending SIGINT if still running.
  - `pub(crate) const PROGRAM: &str = "wf-recorder";` overridable in tests through `Recording::start_with(program: &Path, …)`.

- [ ] **Step 1: Failing tests:** `a_region_records_with_its_geometry`, `an_output_records_by_name`, `audio_names_its_device`, `hardware_uses_vaapi_and_software_x264`, `tall_screens_are_scaled_to_max_height_and_short_ones_not`, `zero_max_height_never_scales`, `stop_sends_sigint_and_returns_the_file` and `dropping_a_recording_sends_sigint` (both with a test script under `tests/fixtures/fake-recorder` that traps INT, writes the `-f` file and exits 0; assert the file exists).
- [ ] **Step 2:** `cargo test -p eave-grab` → FAIL.
- [ ] **Step 3:** Implement; `rustix::process::kill_process(pid, Signal::INT)` for the signal.
- [ ] **Step 4:** Tests → PASS.
- [ ] **Step 5:** Commit `feat(grab): clipboard and wf-recorder`.

### Task 5: Screenshots in the widget

**Files:**
- Create: `plugins/capture/src/shot.rs` (the flow), `plugins/capture/src/notify.rs`, `plugins/capture/src/command.rs`
- Modify: `plugins/capture/src/lib.rs`

**Interfaces:**
- Consumes: `eave_grab::{outputs, window, crop, png, save, file_name, expand, copy_png}`; `Effect::pick`, `Pick`, `Frame`, `Picked`, `Choice`; `eave_hyprland::query("activewindow")`, `query("monitors")`.
- Produces: `enum Message { Act(Act), Captured(Result<Vec<Shot>, Error>), Picked(Option<Picked>), Saved(Result<PathBuf, String>), Tick, Notified(u32, PathBuf), Signal(notify::Signal), … }`; `enum Act { Area, Window, ActiveWindow, Screen, ScreenDelayed, RecordArea, RecordScreen, Stop }`; `enum State { Idle, Capturing { video: bool, mode: Mode }, Picking, Counting { left: u32, then: Then }, Recording { .. }, Saving }`.
  - `pub fn command(template: &str, file: &Path) -> (String, Vec<String>)` → `("sh", ["-c", template with {} → "$1", "sh", file])`.
  - `notify::send(kind: Kind, file: &Path, editor: bool) -> zbus::Result<u32>` and `notify::signals()`, modeled on eave-claude's `src/notify.rs`.
  - Reveal without `reveal`: `org.freedesktop.FileManager1.ShowItems([file:// uri], "")`.
- Flow: `Area`/`Window`/`Screen` → capture all outputs → `Effect::pick(Pick::new(mode, Message::Picked).frames(frames).pointer(cfg.pointer))` → crop from the frozen shots (area, screen) or capture the window live → PNG → save and copy (both off the UI thread) → notify. `ActiveWindow` skips the picker. `ScreenDelayed` counts `delay` down in the item (`counter`, a nudge each second), then captures the focused output. A picked choice with `video` goes to recording (Task 6). While not `Idle`, screenshot acts are ignored.
- `actions()` lists them with ids and subtitles; recording ones only when `eave_grab::available()`.

- [ ] **Step 1: Failing tests** (driving `update` with messages, no I/O): `an_area_asks_for_a_frozen_pick`, `a_cancelled_pick_goes_back_to_idle_without_a_notification`, `a_picked_area_is_cropped_from_the_frozen_frame`, `the_active_window_skips_the_picker`, `acts_while_busy_are_ignored`, `a_delayed_shot_counts_down_then_captures`, `a_failed_capture_notifies_why`, `a_save_that_fails_still_copies_and_says_where`, `commands_get_the_file_as_one_argument` (a path with spaces and quotes), `recording_actions_hide_without_wf_recorder`, `notification_actions_open_reveal_edit_delete`.
- [ ] **Step 2:** `cargo test -p eave-capture` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests → PASS; clippy clean.
- [ ] **Step 5:** Commit `feat(capture): screenshots`.

### Task 6: Recording in the widget

**Files:**
- Create: `plugins/capture/src/record.rs`
- Modify: `plugins/capture/src/lib.rs`

**Interfaces:**
- Consumes: `eave_grab::{Recording, Options, Area, available}`, `eave_pulse::watch()` (the default sink's `name` + `.monitor` for `system`, the default source's `name` for `mic`), `Picked` with `video`.
- A picked area is output-local: add its output's `Shot` `x`/`y` for `Area::Region`, rounded to whole logical pixels; its physical height is the rect's height × the shot's `scale`.
- Item while counting: a `counter` 3→1. While recording: a dot `symbol` in `Tone::Critical` and the elapsed time as `m:ss` (a `label`, ticking each second with `time::every`), `on_press` → `Stop`. Hidden otherwise.

- [ ] **Step 1: Failing tests:** `record_area_picks_with_video_on`, `a_pick_with_video_counts_down_then_records`, `record_area_while_recording_stops`, `stop_while_counting_cancels`, `the_item_shows_the_elapsed_time`, `the_item_hides_when_idle`, `system_audio_records_the_default_sinks_monitor`, `a_recorder_that_fails_to_start_notifies_and_hides`, `stop_is_offered_only_while_recording`.
- [ ] **Step 2:** `cargo test -p eave-capture` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests → PASS.
- [ ] **Step 5:** Commit `feat(capture): screen recording`.

### Task 7: README, a live run, and the user's shortcuts

**Files:**
- Modify: `README.md` (what it does, config keys, action ids and suggested binds in Lua, runtime needs: Hyprland ≥ 0.54 (wlr-screencopy before that), `wf-recorder` for recording, `enforce_permissions` rules as `hl.permission(...)` for `screencopy`, why wf-recorder and not in-process encoding)
- Modify (dotfiles, outside this repo): `~/.config/eave/config.toml`, `~/.dotfiles/hyprland/.config/hypr/hyprland.lua:386-392`, and remove `~/.dotfiles/hyprland/.local/bin/{screenshot,screenrec}` with perch (fran's `perch:dotfiles` skill)

- [ ] **Step 1:** Write the README. Commit `docs: README`.
- [ ] **Step 2:** Build a bar with the plugin from the local checkout (eave-build with a path widget, or a dev bar in the eave worktree) and ask the user to try: each mode, the toggles, the delay, a recording with and without audio, the notification's actions. Fix what they report.
- [ ] **Step 3:** Add to `~/.config/eave/config.toml`: `[[right]] widget = "eaveshell/eave-capture"` with `dir = "~/media/screenshots"`, `recordings_dir = "~/media/screenrecordings"`, `reveal = "kitty -o confirm_os_window_close=0 yazi {}"`. Check `xdg-mime query default image/png` and `video/mp4` are imv and mpv; set them if not.
- [ ] **Step 4:** Replace `hyprland.lua` lines 386–392 with the block in the spec (Super+F `area`, Super+Shift+F `active-window`, Super+R `record-area`; **no Super+Shift+R**). Ask the user to reload Hyprland and press each one.
- [ ] **Step 5:** Remove the two scripts from the dotfiles with perch. Check nothing else uses hyprshot, slurp, grim or hyprpicker (`grep -r` the dotfiles), then ask the user before `sudo -A pacman -Rs` on the ones that are free.
- [ ] **Step 6:** Commit the dotfiles change in their repo, on the user's go-ahead. Creating `eaveshell/eave-capture` on GitHub, removing the `[patch]` once eave-api is published, and the first tag wait for the user.
