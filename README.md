# AimBorder

AimBorder is a screen border overlay for Sinden lightguns on Linux. It draws a click-through frame on top of the desktop, including fullscreen games, so the lightgun camera can see the border.

AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology.

## Features

- White primary border and black outer border, as percentages of the screen height.
- Full-screen 16:9 frame, or a centered 4:3 frame with a configurable sidebar color (`#RRGGBB` or `#RRGGBBAA`).
- Optional PNG frame, scaled to the output. A transparent center stays transparent.
- One overlay per monitor: the focused output, every output, or a named output.
- Built-in presets and named profiles.
- Show the border automatically while a game or emulator is open.
- The overlay is removed entirely while hidden, so the compositor can use direct scanout.

The overlay uses `wlr-layer-shell` on the overlay layer, anchored to the physical screen edge (`exclusive_zone = -1`), with an empty input region so clicks pass through. Hyprland 0.57 shows that layer above both Wayland and XWayland fullscreen windows.

## Install

```sh
cargo install --path . --root ~/.local
```

Or copy a release build onto `PATH`:

```sh
cargo build --release
install -m 0755 target/release/aimborder ~/.local/bin/aimborder
```

The systemd unit expects the binary at `~/.local/bin/aimborder`.

## Commands

```text
aimborder daemon [--config PATH]
aimborder show
aimborder hide
aimborder toggle
aimborder cycle
aimborder preset <name>
aimborder presets
aimborder profile <name>
aimborder profiles
aimborder set [--primary-color HEX] [--primary-width PCT]
               [--outer-enabled BOOL] [--outer-color HEX] [--outer-width PCT]
               [--aspect 16:9|4:3] [--sidebar-color HEX]
               [--image PATH | --clear-image] [--monitor TARGET]
               [--delay-ms MS] [--auto BOOL] [--save]
aimborder status [--json]
aimborder driver start|stop|status|calibrate
aimborder driver recoil on|off|status
aimborder driver autostart on|off
aimborder reload
aimborder quit
aimborder config init [--force]
aimborder config path
```

`show`, `toggle`, `cycle`, `preset`, `profile`, and `set` start a detached daemon when one is not already running. `hide` does nothing successfully when the daemon is stopped. `status` never starts the daemon or the lightgun driver. A stopped daemon reports `running: false` and `visible: false`. `status --json` includes a `driver` object when this version of the program is answering.

`cycle` walks off, then 16:9, then 4:3, then off. A hidden border always counts as off, so the next step is 16:9.

`--save` writes the change into `config.toml`. If a profile is active, the change is stored on that profile. The saved file is plain TOML and does not keep comments from `config init`.

`RUST_LOG=aimborder=info` prints the socket path and watcher messages. The default level is `warn`.

## Configuration

```sh
aimborder config init
```

The file is `~/.config/aimborder/config.toml` (or `$XDG_CONFIG_HOME/aimborder/config.toml`). The directory is mode `0700` and the file is mode `0600`. A missing file uses the built-in defaults.

```toml
monitor = "focused"       # "focused", "all", or an output name such as "DP-1"
start_delay_ms = 0

[primary]
enabled = true
color = "#FFFFFF"
width_percent = 2.0       # percent of output height, clamped to 0.1..=25

[outer]
enabled = true
color = "#000000"
width_percent = 3.0       # clamped to 0..=25; drawn outside the primary border

[aspect]
mode = "16:9"             # or "4:3"
sidebar_color = "#000000" # "#00000000" leaves the side bars transparent

[auto]
enabled = false
poll_interval_ms = 1000

[[auto.rules]]
name = "RetroArch"
window_class = "retroarch"
# window_title = "RetroArch"
# process = "retroarch"
# preset = "default"
# profile = "evening"
# delay_ms = 500

[profiles.evening]
start_delay_ms = 0

[profiles.evening.primary]
color = "#B0B0B0"
width_percent = 1.2

[profiles.evening.outer]
enabled = true
color = "#000000"
width_percent = 2.0

[driver]
# path = "~/Games/SindenLightgun/Lightgun"
autostart = false
```

Widths are a percentage of the output height. On a HiDPI output the percentage is applied to the physical pixel height, which is what the camera sees.

A PNG set with `image_path` (or `aimborder set --image`) replaces the generated border. The image is scaled with bilinear filtering and stored premultiplied, which is what Wayland `ARGB8888` expects. The file must be a regular PNG of at most 32 MiB, and the decoded image must be at most 16384×16384.

`start_delay_ms` waits before the surfaces are mapped. `aimborder hide` during that wait cancels it. Values above one hour are rejected. `poll_interval_ms` is clamped to 100..=60000.

The profile name `default` is reserved. `aimborder profile default` restores the base settings.

## Presets

| Name | Primary | Outer |
| --- | --- | --- |
| `default` | `#FFFFFF` 2.0% | `#000000` 3.0% |
| `blue` | `#00FFFF` 2.5% | `#000000` 2.5% |
| `big` | `#FFFFFF` 3.5% | `#000000` 3.5% |
| `thin-no-outer` | `#FFFFFF` 1.2% | off |
| `thin-with-outer` | `#FFFFFF` 1.2% | `#000000` 2.0% |
| `evening` | `#B0B0B0` 1.2% | `#000000` 2.0% |

Preset names are matched without regard to case. An active preset is drawn on top of the base config or the active profile. It does not clear a custom PNG; clear that with `aimborder set --clear-image` when you want the generated frame.

## Monitors

`monitor = "focused"` follows the monitor Hyprland reports as focused (`j/monitors` on `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`). Until that answer arrives, the first connected output is used. `all` covers every output. A name such as `eDP-2` or `DP-1` must match the Wayland output name exactly.

## Auto show and hide

Set `[auto] enabled = true` and add `[[auto.rules]]`. A rule matches when every field it sets matches. Text is a case-insensitive substring, or a simple `*` glob when the pattern contains a star.

On Hyprland, AimBorder watches `.socket2.sock` for `openwindow>>`, `closewindow>>`, and `windowtitlev2>>`, and reads `j/clients` for the current window list. Process rules, and sessions without Hyprland, also scan `/proc/<pid>/comm` and `/proc/<pid>/cmdline`.

When a rule matches, its optional `preset`, `profile`, and `delay_ms` are applied and the border is shown. When the last matching window or process is gone, the border is hidden only if auto-show was what displayed it. Hiding by hand is left alone until that game closes and a later match starts.

## Lightgun driver

AimBorder can start, stop, and calibrate the Sinden Lightgun Linux driver. It does not include that software. The program is `LightgunMono.exe` in its own folder, started by `/usr/bin/mono`. Normal play passes no extra arguments. Calibration passes `sdl`. AimBorder does not pass `joystick` or `steam`.

```toml
[driver]
# path = "~/Games/SindenLightgun/Lightgun"
autostart = false
```

`path` is only the folder. The interpreter, the program name, and the arguments stay fixed. A leading `~/` is expanded. When `path` is unset, AimBorder looks at the top level of `~/Games` for real directories whose names start with `SindenLightgun`, then checks the known layouts in each release. It does not follow symlinks and it does not scan the rest of your games. Several releases that each contain the driver are reported as ambiguous. A `path` you set is used as written: a missing folder, a symlink, or a folder without `LightgunMono.exe` fails.

`aimborder driver start` starts the driver when no matching copy is already running. That includes a copy you started yourself with `mono LightgunMono.exe`. A second start, including two starts at the same time, does not create another process. `aimborder driver stop` signals only a process whose exact arguments, working directory, and user id match that driver. It sends `SIGTERM`, waits briefly, and escalates only for that same process. It does not use the driver's bundled stop script.

The driver stays running across an AimBorder daemon restart. It is started in its own session, so a short client command cannot kill it. Standard input is closed. Standard output and error append to `$XDG_STATE_HOME/aimborder/driver.log`, or `~/.local/state/aimborder/driver.log` when that variable is unset. On start, a log larger than 2 MiB is moved to `driver.log.1`. When a Sinden lightgun serial port is present (USB `16c0:0f38` on a `ttyACM` device), that session keeps the port as its controlling terminal so a later Wine open cannot hang it up. If the port is missing or cannot be claimed, the driver still starts. After a restart, AimBorder finds it again from its command line, working directory, and user id. Stop still checks the pidfd, start time, and user id before signaling, so a recycled pid is left alone.

`aimborder driver status` is read-only. `state` in the status JSON is `stopped`, `running`, `calibrating`, or `unavailable`. `recoil` is `true`, `false`, or `null`. Plain `aimborder status` prints that as `driver_recoil: on`, `off`, or `unknown`.

`aimborder driver recoil on` and `off` set player 1 `EnableRecoil` in `LightgunMono.exe.config` to `1` or `0`. Only that value changes. `EnableRecoilP2` and the other recoil settings stay as they are, and the rest of the file stays byte for byte. A symlink is left untouched. When the normal driver is already running, AimBorder restarts it so the change takes effect. A stopped driver stays stopped. `aimborder driver recoil status` prints `on` or `off`. This command does not start the daemon. When the daemon is already running, the change goes through it, and a calibration in progress is left alone.

`aimborder driver calibrate` returns as soon as the daemon has taken over. The daemon hides AimBorder's border while calibration runs, because the calibration window draws its own border, and puts the previous border back when calibration exits, fails to launch, crashes, is stopped, or the daemon shuts down. A visible border comes back with the same aspect and settings. A hidden border stays hidden. Auto-show does not map the border over the calibration window. If the normal driver was running, AimBorder stops it, runs calibration, and starts it again afterwards. If it was already stopped, it stays stopped. `aimborder driver stop` during calibration leaves it stopped. A second calibrate request does not start another copy.

`aimborder driver autostart on` and `off` write `[driver] autostart` in `config.toml`. Other settings and comments stay in place. A missing config file is created from the commented default. This command does not start the daemon or the driver. When the daemon is already running, it updates only that auto-start flag. Unsaved border settings, including aspect, widths, and auto mode, stay in place, and a visible border stays visible. `aimborder reload` still reloads the whole config file. When auto-start is on, per-game auto-show starts the driver once for that show transition if it is not already running. A failed start is reported and leaves the border as it is. AimBorder leaves the driver running when a game closes or the border hides.

## Hyprland, while the border is shown

These three behaviors run only in a Hyprland session. AimBorder treats the session as Hyprland when `HYPRLAND_INSTANCE_SIGNATURE` is set and `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` is a real socket. A `hyprctl` binary on disk is not enough. On any other desktop they do nothing and log nothing. AimBorder does not edit Hyprland config files. Changes go through the command socket and disappear when Hyprland reloads, which AimBorder notices and reapplies while the border is still up.

**Edge resize.** Showing the border reads `general:resize_on_border`. When that value is on, AimBorder writes it to `$XDG_STATE_HOME/aimborder/hypr-resize.json` (or `~/.local/state/aimborder/hypr-resize.json`) and then turns it off, so a lightgun trigger near the screen edge does not grab the window border. The file is mode `0600` and names the Hyprland instance. Hiding the border, quitting, or `SIGINT`/`SIGTERM` puts the saved value back only when the live value is still off. If you changed it in the meantime, AimBorder leaves your value. A second show while the border stays visible does not overwrite the saved original. If the read or the save fails, the setting is left alone. A crash, including `SIGKILL`, leaves the file. The next start, or `aimborder hide` when the daemon is not running, restores it for that same Hyprland instance and ignores a file from a different one. When the setting was already off, it stays off and no file is written.

**Fullscreen.** Showing the border fullscreens one game window by address with an explicit set, never a toggle. A window that is already fullscreen is left alone. The choice is the focused window when it is a known game, or an XWayland window that covers nearly the whole monitor the border is on. Known games are `steam_app_` plus digits (House of the Dead 2 Remake's `steam_app_0`), `steam_proton`, a Hyprland `game` tag, or an auto rule, even when auto-show is off. A focused terminal, browser, launcher, or small dialog is not fullscreened, and AimBorder does not reach behind it for a different game. If the game's class arrives late, AimBorder retries a few times and also watches new and focused windows while the border stays up. A window it has already handled is not set again. Hiding the border leaves the game fullscreen.

**Panel hint.** A companion can publish icon rectangles under `$XDG_RUNTIME_DIR/aimborder/markers/<monitor>.json`. While the border is shown and at least one live marker exists, AimBorder reads the cursor from the Hyprland socket and, when the pointer is near a marker, cuts a hole in the border there with a light and dark ring. Generated borders and PNG borders both get the hole. Coordinates are global logical pixels; the buffer is physical pixels, using the output's logical origin and scale. With no marker files, or no cursor source, nothing is drawn and nothing is logged. `aimborder marker set` and `aimborder marker clear` only write or remove those files. They do not start the daemon.

## Hyprland keybind

Add this yourself. AimBorder does not edit Hyprland or Omarchy config:

```
bind = ALT, B, exec, aimborder cycle
```

## systemd user service

`contrib/aimborder.service` runs the daemon as part of the graphical session:

```sh
mkdir -p ~/.config/systemd/user
cp contrib/aimborder.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now aimborder.service
```

`ExecStart` is `%h/.local/bin/aimborder daemon`. Install the binary there first. The unit is not installed by building this repository.

## Control socket

Clients talk to `$XDG_RUNTIME_DIR/aimborder.sock` (mode `0600`). Messages are one JSON object per line and are limited to 8 KiB, with a 2 second timeout. The socket directory must be a real directory owned by you and not group or world writable.

## License

MIT. Copyright (c) 2026 Dylan Coleman.
