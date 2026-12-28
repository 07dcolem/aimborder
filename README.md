# AimBorder

AimBorder 0.3.1 draws a click-through screen border for the [Sinden Lightgun](https://www.sindenlightgun.com/) on Linux. The gun's camera reads a white frame around the picture. On Wayland that frame has to sit above the game, including a fullscreen XWayland window, and it has to ignore the pointer so a trigger pull still reaches the game. One screen-wide border serves both guns: each camera reads the same frame, and AimBorder does not draw a second border.

This is the setup people hit with Hyprland and [Omarchy](https://omarchy.org/), Wine, Proton, and GE-Proton, whether the game was started from Heroic Games Launcher or from Steam. Unity titles such as House of the Dead Remake and House of the Dead 2: Remake are the usual case: the Windows build runs under XWayland, the gun is an absolute mouse, and the camera still needs the border. AimBorder is that border. It is a `wlr-layer-shell` overlay. It does not include the Sinden driver, firmware, or artwork.

AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology Ltd. See [Legal and trademarks](#legal-and-trademarks).

## What 0.3.0 does

The border is one layer-shell surface per target output, on the overlay layer (`Layer::Overlay`), anchored to every edge, with `exclusive_zone = -1` and an empty input region. Keyboard interactivity is off. Clicks and the lightgun trigger pass through. On Hyprland 0.57 that layer stays above fullscreen Wayland windows and fullscreen XWayland windows. While the border is hidden the surfaces are destroyed, so the compositor can use direct scanout.

The generated frame is a white primary border and a black outer border. Widths are a percentage of the output height, which is what the camera sees, including on a HiDPI output. Aspect is full-screen 16:9, or a centered 4:3 rectangle with a sidebar color (`#RRGGBB` or `#RRGGBBAA`). Built-in presets and named profiles change those values. A custom PNG replaces the generated frame; a transparent center stays transparent.

Showing and hiding can follow a game. On Hyprland, AimBorder watches the event socket and falls back to `/proc` for process rules and for sessions without Hyprland.

The same program wraps the official Sinden Linux driver (`LightgunMono.exe` under `/usr/bin/mono`). The driver wants a controlling terminal. Launched from a desktop entry, or left without one when a game opens the lightgun's serial port, it can exit or lose the port. That is the "Sinden mouse stops when game launches" failure. `aimborder driver` starts it in its own session (`setsid`) and, when the Sinden serial port is present, claims that port as the controlling terminal (`TIOCSCTTY`) so a later Wine open cannot hang the session up.

While the border is visible on Hyprland, AimBorder turns off `general:resize_on_border` so a shot near the screen edge does not resize the window, fullscreens the focused game window, and can cut a hole in the border around a companion bar icon.

## Lightgun on Linux

Three separate programs cover three different jobs. You can use any one of them alone.

| Program | Job |
| --- | --- |
| `aimborder` (this repo) | The camera border, and a launch wrapper for the official Linux driver. |
| [`lightgun-relmouse`](#related-projects) | Turns the gun's absolute mouse into a relative virtual mouse for Wine and Proton games that aim with raw input. |
| [`omarchy-lightgun`](#related-projects) | Optional Omarchy 4 bar widget. It calls `aimborder`. It does not draw the border. |

Native emulators that read the lightgun's absolute device themselves, such as RetroArch or MAME, need the border and usually need the driver. They do not need `lightgun-relmouse`. Grabbing the absolute device out from under those emulators takes the gun away from them.

Wine and Proton are the other way around. The X11 driver in Wine (`winex11`) builds raw mouse input from relative motion only. An absolute lightgun still moves the desktop cursor, and a Unity game that aims with raw input never sees a delta, so the crosshair stays put. `lightgun-relmouse` is the workaround for that gap. Details are under [Troubleshooting](#symptoms-and-troubleshooting).

### House of the Dead 2: Remake

This is one working arrangement for House of the Dead 2: Remake on Linux. Names below are samples. Use the prefix and the game folder on your machine.

The game is the Windows build from Heroic Games Launcher, run with GE-Proton11-5 through XWayland. Leave Proton's native Wayland driver off so the game stays on XWayland. House of the Dead Remake is the same class of Unity game; the mod linked here is for House of the Dead 2: Remake.

1. Install the official Sinden Linux software yourself from [Sinden](https://www.sindenlightgun.com/) ([Linux notes on the Sinden wiki](https://www.sindenwiki.org/wiki/Linux_Unix_Guide)). AimBorder does not ship it. Point `[driver] path` at the folder that contains `LightgunMono.exe`, or leave `path` unset and put that release under `~/Games` with a name that starts with `SindenLightgun`. A sample path is `~/Games/SindenLightgun/Lightgun`.

2. Show the border and start the driver:

   ```sh
   aimborder config init
   aimborder driver start
   aimborder show
   ```

   Or let per-game auto-show start both. See [Auto show and hide](#auto-show-and-hide) and [Driver auto-start](#driver-auto-start).

3. In Heroic, set the game's Wine prefix to use the X11 driver without a pointer grab. Sample prefix `~/Games/Heroic/Prefixes/HouseOfTheDead2`:

   ```sh
   WINEPREFIX=~/Games/Heroic/Prefixes/HouseOfTheDead2 \
     wine reg add 'HKCU\Software\Wine\X11 Driver' /v GrabPointer /t REG_SZ /d N /f
   WINEPREFIX=~/Games/Heroic/Prefixes/HouseOfTheDead2 \
     wine reg add 'HKCU\Software\Wine\X11 Driver' /v GrabFullscreen /t REG_SZ /d N /f
   ```

   `GrabPointer=N` stops Wine from confining the pointer. `GrabFullscreen=N` stops the fullscreen grab that pins the cursor in a corner. See ["pointer stuck at screen corners in Wine"](#pointer-stuck-at-screen-corners-in-wine).

4. Install [BepInEx](https://github.com/BepInEx/BepInEx) 5 for 64-bit Windows into the game folder, then [Disc0-LightgunMad's HOTD2 Remake Lightgun Fix](https://github.com/Disc0-LightgunMad/HOTD2-Remake-Lightgun-Fix). Follow those projects' own install steps. AimBorder does not include either project.

   Heroic has to load BepInEx's `winhttp` proxy. Set this environment variable for the game:

   ```text
   WINEDLLOVERRIDES=winhttp=n,b
   ```

   On Steam the same setting is a launch option: `WINEDLLOVERRIDES="winhttp=n,b" %command%`. BepInEx documents the override in [Running under Proton/Wine](https://docs.bepinex.dev/articles/advanced/proton_wine.html).

5. Turn on relative mouse mode in `lightgun-relmouse` before you launch the game. The gun then shows up as a relative mouse, which is what this game's raw input reads. Turn it off again for a native emulator that wants the absolute device.

6. Optional: an auto rule so the border appears with the game. Match the title or class Hyprland actually reports. A title substring is enough:

   ```toml
   [auto]
   enabled = true

   [[auto.rules]]
   name = "House of the Dead 2 Remake"
   window_title = "HOUSE OF THE DEAD 2"
   ```

   With `[driver] autostart = true`, that show also starts the driver if it is not already running.

AimBorder fullscreens a focused game window whose class is `steam_app_` plus digits, `steam_proton`, or a Hyprland `game` tag, and any window an auto rule matches. A sample class used in tests is `steam_app_0`. Match the class your compositor reports for this game. The class is not hardcoded.

## Install

AimBorder needs a Wayland compositor that implements `wlr-layer-shell`. The driver wrapper, when you use it, needs `/usr/bin/mono` and a copy of the official Linux driver that you installed yourself.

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

`--config PATH` is global. The default file is `$XDG_CONFIG_HOME/aimborder/config.toml`, or `~/.config/aimborder/config.toml`.

```text
aimborder [--config PATH] daemon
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
aimborder driver recoil-p2 on|off|toggle|status
aimborder driver autostart on|off
aimborder marker set --monitor NAME --x X --y Y --width W --height H --pid PID
aimborder marker clear --monitor NAME
aimborder reload
aimborder quit
aimborder config init [--force]
aimborder config path
```

Boolean flags accept `1`, `true`, `yes`, `on`, `0`, `false`, `no`, and `off`.

`show`, `toggle`, `cycle`, `preset`, `profile`, and `set` start a detached daemon when one is not already running. `hide` does nothing successfully when the daemon is stopped, and still restores a recorded edge-resize value if the daemon died mid-border. `status` never starts the daemon or the lightgun driver. A stopped daemon reports `running: false` and `visible: false`. `status --json` includes a `driver` object when this version of the program is answering.

`cycle` walks off, then 16:9, then 4:3, then off. A hidden border always counts as off, so the next step is 16:9.

`--save` writes the change into `config.toml`. If a profile is active, the change is stored on that profile. The saved file is plain TOML and does not keep comments from `config init`.

`RUST_LOG=aimborder=info` prints the socket path and watcher messages. The default level is `warn`.

Plain `aimborder status` prints:

```text
running, visible, aspect, preset, profile, monitor
primary_color, primary_width, outer_enabled, outer_color, outer_width
image_path, auto_enabled, auto_matched, presets, profiles
driver, driver_autostart, driver_recoil, driver_recoil_p2, driver_message
```

`driver` is `stopped`, `running`, `calibrating`, or `unavailable`. `driver_recoil` and `driver_recoil_p2` are `on`, `off`, or `unknown`.

## Configuration

```sh
aimborder config init
```

The file is `~/.config/aimborder/config.toml` (or `$XDG_CONFIG_HOME/aimborder/config.toml`). The directory is mode `0700` and the file is mode `0600`. A missing file uses the built-in defaults. `config init` refuses to replace an existing file unless you pass `--force`, and it refuses to replace a symlink.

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

Widths are a percentage of the output height. On a HiDPI output the percentage is applied to the physical pixel height.

A PNG set with `image_path` (or `aimborder set --image`) replaces the generated border. The file is kept as straight RGBA. At draw time it is scaled with bilinear filtering and written as premultiplied `ARGB8888`, which is what the Wayland buffer expects. The file must be a regular PNG of at most 32 MiB, and the decoded image must be at most 16384×16384 and at most 256 MiB of pixels.

`start_delay_ms` waits before the surfaces are mapped. `aimborder hide` during that wait cancels it. Values above one hour (`3600000`) are rejected. `poll_interval_ms` is clamped to 100..=60000.

The profile name `default` is reserved. `aimborder profile default` restores the base settings. At most 64 profiles and 64 auto rules are accepted. Names are at most 128 characters.

## Presets

| Name | Primary | Outer |
| --- | --- | --- |
| `default` | `#FFFFFF` 2.0% | `#000000` 3.0% |
| `blue` | `#00FFFF` 2.5% | `#000000` 2.5% |
| `big` | `#FFFFFF` 3.5% | `#000000` 3.5% |
| `thin-no-outer` | `#FFFFFF` 1.2% | off |
| `thin-with-outer` | `#FFFFFF` 1.2% | `#000000` 2.0% |
| `evening` | `#B0B0B0` 1.2% | `#000000` 2.0% |

Preset names are matched without regard to case. An active preset is drawn on top of the base config or the active profile. It does not clear a custom PNG. Clear that with `aimborder set --clear-image` when you want the generated frame.

## Monitors

`monitor = "focused"` follows the monitor Hyprland reports as focused (`j/monitors` on `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`). Until that answer arrives, the output with the lowest id is used. `all` covers every output. A name such as `eDP-2` or `DP-1` must match the Wayland output name exactly.

## Auto show and hide

Set `[auto] enabled = true` and add `[[auto.rules]]`. A rule matches when every field it sets matches. Text is a case-insensitive substring, or a simple `*` glob when the pattern contains a star. `process` is compared with `/proc/<pid>/comm` and `/proc/<pid>/cmdline`.

On Hyprland, AimBorder watches `.socket2.sock` for `openwindow>>`, `closewindow>>`, and `windowtitlev2>>`, and reads `j/clients` for the current window list. Process rules, and sessions without Hyprland, also scan `/proc`.

When a rule matches, its optional `preset`, `profile`, and `delay_ms` are applied and the border is shown. When the last matching window or process is gone, the border is hidden only if auto-show was what displayed it. Hiding by hand is left alone until that game closes and a later match starts.

## Lightgun driver

AimBorder can start, stop, and calibrate the Sinden Lightgun Linux driver. It does not include that software. Download it from [Sinden](https://www.sindenlightgun.com/). The [Linux and Unix guide](https://www.sindenwiki.org/wiki/Linux_Unix_Guide) is the upstream description of `LightgunMono.exe` and Mono.

The program is `LightgunMono.exe` in its own folder, started by `/usr/bin/mono`. Normal play passes no extra arguments. Calibration passes `sdl`. AimBorder does not pass `joystick` or `steam`.

```toml
[driver]
# path = "~/Games/SindenLightgun/Lightgun"
autostart = false
```

`path` is only the folder. The interpreter, the program name, and the arguments stay fixed. A leading `~/` is expanded. When `path` is unset, AimBorder looks only at the top level of `~/Games` for real directories whose names start with `SindenLightgun`. Inside each of those, it searches child directories with the same prefix first, in name order, and then the directory itself. In each folder it looks for `LightgunMono.exe` in this order on x86_64: `PCversion/Standard/Lightgun`, `PCversion/Ubuntu_Version22_04_Beta/LightgunUbuntu_22_04`, `SteamdeckVersion/Lightgun`, `ARMversion/Pi5/Lightgun`, `ARMversion/Pi/Lightgun`, `Lightgun`, then the directory itself. On aarch64 the Pi layouts are tried first. It does not follow symlinks and it does not scan the rest of your games. Several releases that each contain the driver are reported as ambiguous. A `path` you set is used as written: a missing folder, a symlink, or a folder without `LightgunMono.exe` fails.

### Why the wrapper exists

The Linux driver is a Mono program that expects to be started from a terminal. The Sinden wiki tells you to `cd` to the folder and run `mono LightgunMono.exe`. A panel button or a desktop file that just execs Mono leaves the process with no controlling terminal.

When a game starts, Wine opens the lightgun's USB serial port. If that port is the driver's controlling terminal, the open can hang the driver up and the cursor freezes or the process exits. People describe this as "Sinden mouse stops when game launches" or "the driver exits when the game starts".

`aimborder driver start` avoids that:

- `setsid` puts the driver in its own session and process group, so closing the client command does not signal it.
- Standard input is `/dev/null`. Standard output and error append to the log below.
- If a Sinden serial port is present (USB `16c0:0f38` on a `ttyACM` device), the child opens it and claims it with `TIOCSCTTY`, and keeps that descriptor across exec. The kernel then treats the port as the session's controlling terminal, and a later Wine open does not hang the driver up.
- If the port is missing or cannot be claimed, the driver still starts. AimBorder logs that and continues.
- When more than one matching port exists, only the lowest `ttyACM` index is claimed.

`aimborder driver start` starts the driver when no matching copy is already running. That includes a copy you started yourself with `mono LightgunMono.exe`. A second start, including two starts at the same time, does not create another process. `aimborder driver stop` signals only a process whose exact arguments, working directory, and user id match that driver. It sends `SIGTERM`, waits briefly, and escalates only for that same process. It does not use the driver's bundled stop script.

The driver stays running across an AimBorder daemon restart. After a restart, AimBorder finds it again from its command line, working directory, and user id. Stop still checks the pidfd, start time, and user id before signaling, so a recycled pid is left alone.

The log is `$XDG_STATE_HOME/aimborder/driver.log`, or `~/.local/state/aimborder/driver.log` when that variable is unset. On start, a log larger than 2 MiB is moved to `driver.log.1`.

`aimborder driver status` is read-only. `state` in the status JSON is `stopped`, `running`, `calibrating`, or `unavailable`. `recoil` and `recoil_p2` are `true`, `false`, or `null`. Plain `aimborder status` prints those as `driver_recoil` and `driver_recoil_p2`: `on`, `off`, or `unknown`.

### Recoil

`aimborder driver recoil on` and `off` set player 1 `EnableRecoil` in `LightgunMono.exe.config` to `1` or `0`. Only that value changes. `EnableRecoilP2` and the other recoil settings stay as they are, and the rest of the file stays byte for byte. A symlink is left untouched. When the normal driver is already running, AimBorder restarts it so the change takes effect. A stopped driver stays stopped. `aimborder driver recoil status` prints `on` or `off`. This command does not start the daemon. When the daemon is already running, the change goes through it, and a calibration in progress is left alone.

`aimborder driver recoil-p2 on`, `off`, and `toggle` do the same for player 2 `EnableRecoilP2`. `toggle` flips that one digit. `status` prints `on` or `off`. Player 1 `EnableRecoil` stays as it is. A missing `EnableRecoilP2` is left missing, and `aimborder status --json` reports `driver.recoil_p2` as `null`. The same restart rule applies: a running normal driver is restarted, a stopped driver stays stopped, and calibration is left alone.

### Calibration

`aimborder driver calibrate` returns as soon as the daemon has taken over. The daemon hides AimBorder's border while calibration runs, because the calibration window draws its own border, and puts the previous border back when calibration exits, fails to launch, crashes, is stopped, or the daemon shuts down. A visible border comes back with the same aspect and settings. A hidden border stays hidden. Auto-show does not map the border over the calibration window. If the normal driver was running, AimBorder stops it, runs calibration, and starts it again afterwards. If it was already stopped, it stays stopped. `aimborder driver stop` during calibration leaves it stopped. A second calibrate request does not start another copy.

### Driver auto-start

`aimborder driver autostart on` and `off` write `[driver] autostart` in `config.toml`. Other settings and comments stay in place. A missing config file is created from the commented default. This command does not start the daemon or the driver. When the daemon is already running, it updates only that auto-start flag. Unsaved border settings, including aspect, widths, and auto mode, stay in place, and a visible border stays visible. `aimborder reload` still reloads the whole config file.

When auto-start is on, per-game auto-show starts the driver once for that show transition if it is not already running. A failed start is reported and leaves the border as it is. AimBorder leaves the driver running when a game closes or the border hides.

## Hyprland, while the border is shown

These three behaviors run only in a Hyprland session. AimBorder treats the session as Hyprland when `HYPRLAND_INSTANCE_SIGNATURE` is set and `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` is a real socket. A `hyprctl` binary on disk is not enough. On any other desktop they do nothing and log nothing. AimBorder does not edit Hyprland config files. Changes go through the command socket and disappear when Hyprland reloads, which AimBorder notices and reapplies while the border is still up.

### Edge resize

Showing the border reads `general:resize_on_border`. When that value is on, AimBorder writes it to `$XDG_STATE_HOME/aimborder/hypr-resize.json` (or `~/.local/state/aimborder/hypr-resize.json`) and then turns it off, so a lightgun trigger near the screen edge does not grab the window border. The file is mode `0600` and names the Hyprland instance. Hiding the border, quitting, or `SIGINT`/`SIGTERM` puts the saved value back only when the live value is still off. If you changed it in the meantime, AimBorder leaves your value. A second show while the border stays visible does not overwrite the saved original. If the read or the save fails, the setting is left alone.

A crash, including `SIGKILL`, leaves the file. The next start, or `aimborder hide` when the daemon is not running, restores it for that same Hyprland instance and ignores a file from a different one. When the setting was already off, it stays off and no file is written.

This is the fix for "clicking near the screen edge resizes the game window".

### Fullscreen

Showing the border fullscreens one game window by address with an explicit set (`dispatch hl.dsp.window.fullscreen` with `action = "set"`), never a toggle. A window that is already fullscreen (Hyprland fullscreen mode 2) is left alone. The choice is the focused window when it is a known game, or an XWayland window that covers at least nine tenths of the monitor the border is on. Known games are a class of `steam_app_` plus digits, `steam_proton`, a Hyprland `game` tag, or an auto rule, even when auto-show is off. A focused terminal, browser, launcher, or small dialog is not fullscreened, and AimBorder does not reach behind it for a different game. If the game's class arrives late, AimBorder retries five times, 400 ms apart, and also watches new and focused windows while the border stays up. A window it has already handled is not set again. Hiding the border leaves the game fullscreen.

### Panel icon cutout

A companion can publish icon rectangles under `$XDG_RUNTIME_DIR/aimborder/markers/<monitor>.json`. While the border is shown and at least one live marker exists, AimBorder reads the cursor from the Hyprland socket. When the pointer comes within 64 logical pixels of a marker, it cuts a hole in the border there: the icon rectangle becomes transparent, two physical pixels outside it are white, and one physical pixel outside that is black. Generated borders and PNG borders both get the hole. Coordinates in the file are global logical pixels. The buffer is physical pixels, using the output's logical origin and scale. With no marker files, or no cursor source, nothing is drawn and nothing is logged.

```sh
aimborder marker set --monitor DP-1 --x 1800 --y 0 --width 32 --height 24 --pid 1000
aimborder marker clear --monitor DP-1
```

`x` and `y` may be negative, from -100000 to 100000, for a monitor left of or above the origin. Width and height are from 1 to 512. The pid must be a running user process. The file is JSON version `1`, mode `0600`, and at most 1024 bytes. At most 16 live markers are used. A dead pid is removed on the next read. A file AimBorder cannot parse is skipped and left in place. These commands only write or remove those files. They do not start the daemon.

The Omarchy bar widget publishes its own icon this way. You do not need to call `marker set` by hand for that.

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

`ExecStart` is `%h/.local/bin/aimborder daemon`. Install the binary there first. The unit is not installed by building this repository. It is `PartOf=graphical-session.target` and restarts on failure after one second.

## Control socket

Clients talk to `$XDG_RUNTIME_DIR/aimborder.sock` (mode `0600`). Messages are one JSON object per line and are limited to 8 KiB, with a 2 second timeout. The socket directory must be a real directory owned by you and not group or world writable. The daemon itself is given 2 seconds to publish the socket after a client starts it.

## Symptoms and troubleshooting

### "Sinden mouse stops when game launches"

The driver exits when the game starts, or the cursor dies as the game takes the USB port. The Linux driver was started without a controlling terminal, and Wine's open of `ttyACM*` hung the session up.

Start the driver with `aimborder driver start` (or `[driver] autostart = true` so auto-show does it). Confirm `aimborder driver status` says `running` after the game is open. If it still exits, read `~/.local/state/aimborder/driver.log`. AimBorder only claims USB `16c0:0f38` on `ttyACM`. A missing port is logged, and the driver still starts, but it then has no terminal claim.

Stopping the driver with the vendor stop script, or with a bare `kill` of every `mono` process, is outside this wrapper. `aimborder driver stop` only signals a process it can identify as this driver.

### "border hidden behind fullscreen game"

The overlay has to be on the `wlr-layer-shell` overlay layer. Hyprland 0.57 shows that layer above fullscreen Wayland and XWayland windows. If the border disappears only while a game is fullscreen, the compositor is not keeping the overlay layer above fullscreen surfaces. GNOME (Mutter) and a bare X11 session cannot show this overlay at all.

Hiding the border removes the surfaces on purpose, so a compositor can direct-scan the game. `aimborder status` prints `visible: false` in that case. `aimborder show` maps them again.

A PNG whose center is opaque will also cover the game. The center of a custom frame has to be transparent.

### "lightgun moves the cursor but the crosshair doesn't move in Proton game"

Also called "raw input ignores absolute mouse".

The desktop cursor follows the gun, and the game's crosshair does not. Unity games such as House of the Dead 2: Remake read raw mouse motion. In Wine's X11 driver, raw motion is taken from relative valuators only. An absolute lightgun produces absolute pointer motion, so the cursor moves and the raw-input stream stays empty.

Upstream Wine does not turn that absolute motion into raw deltas. [Proton issue #10189](https://github.com/ValveSoftware/Proton/issues/10189) describes the related `winex11` valuator mix-up on XWayland (relative deltas read as absolute, or dropped when only relative valuators are accepted). [Wine merge request 7429](https://gitlab.winehq.org/wine/wine/-/merge_requests/7429) (`winex11: Support absolute rawinput events and use window-relative coordinates`) was closed without being merged, so current Wine and Proton still do not feed an absolute device to raw input.

`lightgun-relmouse` is the userspace workaround. It grabs the absolute gun and emits a relative virtual mouse, which `winex11` can turn into raw deltas. Enable it for this kind of game. Leave it off for RetroArch, MAME, and anything else that already reads the absolute device.

The aiming mod linked in the [House of the Dead 2 example](#house-of-the-dead-2-remake) is a separate piece. It changes how that game maps the pointer. It does not make `winex11` accept an absolute device.

### "pointer stuck at screen corners in Wine"

Wine's Wayland driver, and the X11 driver's pointer grab, can pin the cursor in a corner as soon as the game confines it. Run the game on XWayland (do not set Proton's native Wayland driver), and set `GrabPointer` and `GrabFullscreen` to `N` under `HKCU\Software\Wine\X11 Driver`, as in the worked example.

### "clicking near the screen edge resizes the game window"

Hyprland's `general:resize_on_border` treats a press at the screen edge as a resize. A lightgun trigger is that press. AimBorder turns the setting off while the border is visible and restores it on hide. After a crash, run `aimborder hide` or start AimBorder again. Both paths restore the saved value for the same Hyprland instance. See [Edge resize](#edge-resize).

## FAQ

**Does AimBorder include the Sinden driver?**
No. Install the official Linux build yourself. AimBorder only starts `LightgunMono.exe` from a folder you configure, or from a `SindenLightgun*` directory at the top of `~/Games`.

**Does the border eat clicks?**
No. The input region is empty, and the layer does not take the keyboard.

**Can I use the border without the driver wrapper?**
Yes. `aimborder show` never starts the driver. `aimborder driver start` never shows the border. Auto-start is the only path that starts the driver from a border show, and only when `[driver] autostart` is true and auto-show is what displayed the border.

**Does closing the game stop the driver?**
No. The driver keeps running when the border hides. Stop it with `aimborder driver stop`.

**Does hiding the border un-fullscreen the game?**
No. The game stays fullscreen.

**Which monitor?**
`focused` follows Hyprland's focused output. `all` is every output. Any other value is an exact Wayland output name.

**What is a profile versus a preset?**
Presets are the six built-in color and width combinations. Profiles are named blocks in `config.toml`. `aimborder profile default` clears the active profile and returns to the base file.

**Where do logs and state go?**

| Path | What |
| --- | --- |
| `~/.config/aimborder/config.toml` | Config. `$XDG_CONFIG_HOME` wins when it is set. |
| `~/.local/state/aimborder/driver.log` | Driver stdout and stderr. `$XDG_STATE_HOME` wins. |
| `~/.local/state/aimborder/driver.log.1` | Previous log, after a 2 MiB rotation. |
| `~/.local/state/aimborder/hypr-resize.json` | Saved `resize_on_border` value for crash recovery. |
| `$XDG_RUNTIME_DIR/aimborder.sock` | Control socket. |
| `$XDG_RUNTIME_DIR/aimborder/markers/<monitor>.json` | Companion icon rectangle. |
| `$XDG_RUNTIME_DIR/aimborder-driver.lock` | Driver operation lock. Do not delete it out from under a running command. |

## Compatibility

| Piece | Tested | Elsewhere |
| --- | --- | --- |
| Compositor | Hyprland 0.57 | Sway, River, and Niri should render the border, because they implement `wlr-layer-shell`. The Hyprland helpers (auto IPC, edge resize, fullscreen, cursor hole) no-op there. GNOME (Mutter) and X11 cannot show the overlay. |
| Desktop | Omarchy 4.6 | Other Hyprland setups use the same binary. The bar widget is a separate Omarchy 4 plugin. |
| Windows games | GE-Proton11-5, XWayland | Other Proton and Wine builds are untested. Native Wayland Wine is the wrong path for this border plus the pointer-grab workaround. |
| Sinden Linux driver | V2.05 (`LightgunMono.exe` via `/usr/bin/mono`) | Other releases that still ship that executable in a known layout can be discovered. AimBorder does not pass `joystick` or `steam`. |
| Sinden firmware | 2.1 | Other firmware is untested. AimBorder never writes firmware. |

## Known limits

- One process, one driver folder. Two installed releases under `~/Games` are an error until you set `[driver] path`.
- One serial port is claimed, the lowest matching `ttyACM` index.
- AimBorder edits only player 1 `EnableRecoil` and player 2 `EnableRecoilP2`, and only from `aimborder driver recoil` and `aimborder driver recoil-p2`.
- The driver is not stopped when a game closes.
- Fullscreen is Hyprland-only, one window, and it is not undone on hide.
- The edge-resize guard is Hyprland-only. It restores the value only when the live setting is still off and the instance signature matches.
- The icon hole is Hyprland-only, and only while a live marker file exists and the pointer is within 64 logical pixels.
- Custom PNG files are capped at 32 MiB on disk, 16384 pixels on a side, and 256 MiB decoded.
- `aimborder set --save` rewrites `config.toml` without the comments from `config init`.
- AimBorder does not edit Hyprland, Omarchy, Wine, or the game's files, except `EnableRecoil` and `EnableRecoilP2` when you run the recoil commands.

## Related projects

- **lightgun-relmouse** is a standalone program that converts an absolute lightgun mouse into a relative virtual mouse for Wine and Proton raw-input games. It is not part of this repository. Use it with House of the Dead 2: Remake and similar Unity games. Leave it off for emulators that read the absolute device.
- **omarchy-lightgun** is an optional Omarchy 4 bar widget (`io.github.07dcolem.aimborder`). Left-click opens quick settings, right-click toggles the border, middle-click cycles off, 16:9, 4:3, off. The panel calls `aimborder` for the border, presets, profiles, and the driver, and it publishes the bar-icon rectangle that AimBorder cuts out. It does not install AimBorder or the driver, and it does not draw the border itself.

Arcade emulators that need several lightguns at once are outside both of those programs. [DemulShooter](https://github.com/argonlefou/DemulShooter) by argonlefou is the usual tool on that side. It is not required for the House of the Dead 2: Remake example above.

## Legal and trademarks

AimBorder is an independent tool for use with the Sinden Lightgun. "For the Sinden Lightgun" and "works with" are nominative use. AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology Ltd.

Sinden and Sinden Lightgun are trademarks of their owner. All other trademarks belong to their respective owners, including SEGA, MegaPixel Studio, Valve, Proton, GE-Proton, Steam, GOG, Heroic Games Launcher, Wine, Hyprland, and Omarchy.

The official driver, firmware, logos, and artwork stay on [sindenlightgun.com](https://www.sindenlightgun.com/) and the [Sinden wiki](https://www.sindenwiki.org/wiki/Linux_Unix_Guide). This repository does not bundle or reproduce them.

House of the Dead 2: Remake aiming uses third-party mods. Credit and follow the upstream projects. Do not treat this README as their documentation:

- [BepInEx](https://github.com/BepInEx/BepInEx) and [its Proton/Wine notes](https://docs.bepinex.dev/articles/advanced/proton_wine.html)
- [HOTD2 Remake Lightgun Fix](https://github.com/Disc0-LightgunMad/HOTD2-Remake-Lightgun-Fix) by Disc0-LightgunMad
- [DemulShooter](https://github.com/argonlefou/DemulShooter) by argonlefou

Nothing here describes a DRM or licensing bypass. The Wine settings above are pointer-grab and DLL-load options published by Wine and by BepInEx.

## License

MIT. Copyright (c) 2026 Dylan Coleman.
