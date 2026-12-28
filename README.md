# <img src="assets/logo.svg" width="40" height="40" align="top" alt=""> AimBorder

AimBorder 0.3.2 draws one click-through lightgun border on a Linux Wayland desktop so a camera lightgun can see the edges of the picture. A [Sinden Lightgun](https://www.sindenlightgun.com/) aims by reading that frame. On Hyprland, including [Omarchy](https://omarchy.org/), a fullscreen game covers an ordinary window, so the border has to be a `wlr-layer-shell` overlay that stays above the game and ignores the pointer.

<img src="assets/banner.png" width="800" alt="AimBorder banner: a white lightgun tracking border around a generic scene, with a lightgun aimed at the screen">

On that overlay, one border stays above any fullscreen game, for one camera lightgun or two. Native emulators and Wine or Proton games share the same frame. Each camera reads it. AimBorder does not draw a second border, and it does not ship the Linux driver, firmware, logos, or artwork from Sinden. You install those yourself. Relative mouse movement and two-player virtual gamepads belong to [lightgun-relmouse](https://github.com/07dcolem/lightgun-relmouse). An optional Omarchy bar panel is [Lightgun](https://github.com/07dcolem/omarchy-lightgun).

The usual jobs are:

- A Sinden-style camera lightgun on Linux, under Hyprland or another Wayland compositor, that needs a white frame around the picture.
- Any fullscreen game whose own window would cover an ordinary border.
- A Wine or Proton game on XWayland that aims from raw input, including a Unity lightgun game. The desktop cursor can move while the crosshair stays put, until something publishes relative motion.
- A game that accepts gamepad aim, including two players, each on a virtual gamepad.
- RetroArch or MAME, when the emulator already reads the gun's absolute device. Those need the border and usually the driver.

AimBorder is an independent project. It is not affiliated with, endorsed by, or sponsored by Sinden Technology Ltd.

<img src="assets/border-on-screen.png" width="800" alt="Illustration of AimBorder's black outer border and white inner border around a generic game scene, with a panel-icon cutout">

## Contents

- [How the programs fit together](#how-the-programs-fit-together)
- [Features](#features)
- [How it works](#how-it-works)
- [Requirements](#requirements)
- [Installation](#installation)
- [Quick start](#quick-start)
- [Commands](#commands)
- [Configuration](#configuration)
- [Presets and aspect](#presets-and-aspect)
- [Monitors](#monitors)
- [Auto show and hide](#auto-show-and-hide)
- [Lightgun driver](#lightgun-driver)
- [Hyprland, while the border is shown](#hyprland-while-the-border-is-shown)
- [Keybind](#keybind)
- [systemd user service](#systemd-user-service)
- [Control socket](#control-socket)
- [One player](#one-player)
- [Two players](#two-players)
- [Troubleshooting](#troubleshooting)
- [FAQ](#faq)
- [Compatibility and limitations](#compatibility-and-limitations)
- [Uninstall](#uninstall)
- [Example setup: THE HOUSE OF THE DEAD 2: Remake](#example-setup-the-house-of-the-dead-2-remake)
- [Related projects](#related-projects)
- [Trademarks](#trademarks)
- [License](#license)

## How the programs fit together

A camera lightgun on Wayland needs three different jobs. Each repository does one of them. AimBorder and lightgun-relmouse each work on their own. The Lightgun panel is optional and depends on AimBorder, lightgun-relmouse, or both. A game that places its own crosshairs may also need a mod written for that title. One worked example is at the end of this page.

| Program | What it does |
| --- | --- |
| [AimBorder](https://github.com/07dcolem/aimborder) (this repository) | Draws the white tracking border on the Wayland overlay layer, and starts, stops, and calibrates the Linux driver from Sinden. |
| [lightgun-relmouse](https://github.com/07dcolem/lightgun-relmouse) | Grabs each gun's absolute mouse. Single-player mode publishes one relative virtual mouse. Two-player mode publishes one virtual uinput gamepad per gun. |
| [Lightgun](https://github.com/07dcolem/omarchy-lightgun) | Optional Omarchy bar panel. It depends on AimBorder, lightgun-relmouse, or both, and only calls them. It does not draw the border and it does not grab the pointer. |

Native emulators that already read the lightgun's absolute device, such as RetroArch or MAME, need the border and usually need the driver. Leave lightgun-relmouse off for those. Grabbing the absolute device takes the gun away from the emulator.

Wine and Proton are the other way around on the setup this was tested with (GE-Proton11-5 on XWayland). There, the X11 driver in Wine (`winex11`) builds raw mouse input from relative motion. An absolute lightgun still moves the desktop cursor, and a game that aims with raw input never sees a delta, so the crosshair stays put. lightgun-relmouse is the userspace workaround. Two guns cannot be two mice inside one Wine process, so two-player aiming uses two virtual gamepads instead. Other games were not part of that test. Details are in [Troubleshooting](#troubleshooting) and in the [two-player walkthrough](#two-players). The tested game is named in the [example setup](#example-setup-the-house-of-the-dead-2-remake).

## Features

- One click-through overlay per target output, on the `wlr-layer-shell` overlay layer, above fullscreen Wayland and XWayland windows on Hyprland 0.57.
- A generated frame: black outer band, white inner band. Widths are a percentage of the screen height, including on a HiDPI output.
- Full-screen 16:9, or a centered 4:3 picture with side bars. Six built-in presets and named profiles in the config file.
- An optional PNG in place of the generated frame. A transparent center stays transparent.
- Show, hide, toggle, and a cycle of off, then 16:9, then 4:3, then off.
- Per-game auto show and hide on Hyprland, with a `/proc` fallback for process rules and for sessions that are not Hyprland.
- A wrapper for `LightgunMono.exe` under `/usr/bin/mono`. The wrapper gives the driver its own session and, when a matching serial port is present, claims that port as the controlling terminal so a later Wine open does not hang the driver up.
- Player 1 and player 2 recoil switches (`EnableRecoil` and `EnableRecoilP2`), calibration, and optional auto-start when a game shows the border.
- On Hyprland, while the border is visible: turn off edge-resize, fullscreen one game window, and cut a hole in the border around a companion bar icon.
- A Unix socket for the Lightgun panel and for scripts. Nothing here edits Hyprland, Omarchy, or Wine config files.

## How it works

### The border

The daemon maps one layer-shell surface per target output. The namespace is `aimborder`. The layer is `Layer::Overlay`, anchored to every edge, with `exclusive_zone = -1`, an empty input region, and keyboard interactivity off. Clicks and the lightgun trigger pass through to the game. While the border is hidden the surfaces are destroyed, so the compositor can use direct scanout.

The generated frame is painted in physical pixels. The outermost band is the outer color (black by default). Inside that is the primary color (white by default). The rest of the buffer is transparent, which is what lets the game show through. Widths are `round(screen_height_px * percent / 100)`. On a HiDPI output the height is the physical buffer height, logical height times scale.

`16:9` borders the whole output. `4:3` borders a centered rectangle whose width is `min(output_width, round(output_height * 4 / 3))` and whose height is the full output. Side bars fill the leftover left and right. A 16:9 monitor gets black side bars at the default sidebar color. A monitor that is already 4:3 or narrower has no side bars. `#RRGGBBAA` is accepted; `#00000000` leaves the side bars transparent.

A PNG set with `image_path` replaces that generated frame. The file is decoded as straight RGBA, scaled with bilinear filtering to the buffer, and uploaded as premultiplied `ARGB8888`. The center of a custom frame has to be transparent or it covers the game.

### Finding the gun after a reboot

`/dev/ttyACM*` and `/dev/input/event*` numbers are assigned by the kernel in probe order. They change after a reboot, a replug, or another USB device enumerating first. AimBorder does not store either number.

The serial port is the gun's USB serial device. The Linux driver expects a controlling terminal, and a later open of that port by Wine can hang the session up if the port is not already the driver's controlling terminal. On every `aimborder driver start`, and on every restart after a recoil change, AimBorder walks `/sys/class/tty` again:

1. Keep names that are `ttyACM` plus 1 to 4 digits.
2. Resolve that tty's sysfs `device` directory.
3. Accept the device when `idVendor` / `idProduct`, or a `PRODUCT=vendor/product` line in `uevent`, is USB vendor `16c0` and product `0f38`, `0f39`, `0f01`, or `0f02`. The same check walks up to eight parent directories, which is where the USB identity usually sits.
4. Sort by the `ttyACM` index and claim the lowest match that is a real character device under `/dev`.

A number from the previous boot is never read back from a file. If several guns are plugged in, only the lowest `ttyACM` index is claimed, and the log says so. The other ports are not the controlling terminal, so opening them does not hang this session up. If no match is present, or the node is not a character device, the driver still starts and the log says the terminal was not claimed.

Those four product ids are the ones lightgun-relmouse also uses. `0f38` is the current player-1 id and `0f01` is the older player-1 id. `0f39` is the current player-2 id and `0f02` is the older player-2 id. AimBorder accepts all four as Sinden serial ports. It does not decide which gun is player 1 by product id. Player 1 and player 2 recoil are two keys in the driver config, described below.

AimBorder never opens `/dev/input/eventN`. That node is the absolute mouse the compositor sees. [lightgun-relmouse](https://github.com/07dcolem/lightgun-relmouse) enumerates evdev devices and matches the name substring `SindenLightgun Mouse`, vendor `16c0`, and those product ids (player 1 tries `0f38` then `0f01`; player 2 tries `0f39` then `0f02`), then the physical path and the event path. Leave its `device_path` unset and a new event number is picked up the next time it looks. A pinned `/dev/input/eventN` stays pinned and misses the gun after the kernel assigns a different number. While lightgun-relmouse is running, a disconnect moves that slot to waiting and the next poll (about twice a second) attaches again when a matching device returns.

### The driver wrapper

The program is always `/usr/bin/mono` and the executable is always `LightgunMono.exe` in the folder you configure. Normal play passes no extra arguments. Calibration passes `sdl`. AimBorder does not pass `joystick` or `steam`. It will still recognize a copy you started yourself with those extra arguments, so start and stop do not launch a second process on top of one.

`aimborder driver start` runs the driver with `setsid`, so it has its own session and process group. Closing the terminal command does not signal it. Standard input is `/dev/null`. Standard output and standard error append to the log below. When a matching serial port was found, the child opens it without `O_CLOEXEC` and calls `TIOCSCTTY`, and keeps that descriptor across exec. The kernel then treats the port as the session's controlling terminal.

The driver runs in its own session, so it keeps running when the AimBorder daemon exits. After a daemon restart, AimBorder finds it again from its command line, working directory, and user id. Stop checks a pidfd, the process start time, and the user id before it signals, so a recycled pid is left alone.

## Requirements

- Linux with a Wayland session.
- A compositor that implements `wlr-layer-shell`. Hyprland does. Sway, River, and Niri should show the border. GNOME (Mutter) and a bare X11 session cannot show this overlay.
- Rust 1.86 or newer to build from source (`rust-version` in `Cargo.toml`). A release build of this tree speaks Wayland from Rust and links the C library and libgcc, not libwayland.
- For the driver wrapper only: `/usr/bin/mono` must exist and be executable, and you must have installed the Linux driver from Sinden yourself. AimBorder does not download it.
- Permission to open the gun's `/dev/ttyACM*` device if you want the controlling-terminal claim. If that open fails, the driver still starts and the log says the port was not claimed. The [Sinden Linux and Unix guide](https://www.sindenwiki.org/wiki/Linux_Unix_Guide) describes the group membership their software expects. AimBorder does not change groups, write udev rules, or install packages.
- lightgun-relmouse, when you use it, also needs permission to open `/dev/input/event*` and `/dev/uinput`. That is that program's requirement, not this one's.

AimBorder does not require Omarchy. The bar panel does.

## Installation

Clone the public repository and install the binary into your user bin directory:

```sh
git clone https://github.com/07dcolem/aimborder.git
cd aimborder
cargo install --path . --root ~/.local
```

`cargo install --root ~/.local` puts the binary at `~/.local/bin/aimborder`. The systemd unit expects that path. Make sure `~/.local/bin` is on `PATH`.

Or build a release binary and copy it into `~/.local/bin`:

```sh
cargo build --release
mkdir -p ~/.local/bin
install -m 0755 target/release/aimborder ~/.local/bin/aimborder
```

Check the version:

```sh
aimborder --version
```

This repository does not install the Linux driver from Sinden, lightgun-relmouse, the Omarchy panel, or any game. Those stay in their own install steps.

## Quick start

```sh
aimborder config init
aimborder driver start
aimborder show
aimborder status
```

`config init` writes `~/.config/aimborder/config.toml` (mode `0600`, directory mode `0700`). It refuses to replace an existing file unless you pass `--force`, and it refuses to replace a symlink. A missing file is fine: the daemon uses the built-in defaults, which are a white 2% inner border and a black 3% outer border on the focused monitor.

`driver start` does nothing useful until `LightgunMono.exe` is on disk. Point `[driver] path` at that folder, or leave `path` unset and put the release under `~/Games` in a directory whose name starts with `SindenLightgun`. See [Lightgun driver](#lightgun-driver).

`show` starts a detached daemon if one is not already running, then maps the border. `status` never starts the daemon or the driver.

Hide it, or cycle the shape:

```sh
aimborder hide
aimborder cycle
```

`cycle` walks off, then 16:9, then 4:3, then off. A hidden border always counts as off, so the next step is 16:9 even if the last visible shape was 4:3.

## Commands

`--config PATH` is global. The default file is `$XDG_CONFIG_HOME/aimborder/config.toml`, or `~/.config/aimborder/config.toml` when that variable is unset or empty.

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

Boolean flags accept `1`, `true`, `yes`, `on`, `0`, `false`, `no`, and `off`, in any case.

`show`, `toggle`, `cycle`, `preset`, `profile`, and `set` start a detached daemon when one is not already running. The daemon is placed in its own process group so closing the terminal does not signal it. `hide` succeeds when the daemon is stopped. It prints `border hidden (aimborder is not running)` and still restores a recorded edge-resize value if the daemon died while the border was up. `status` and `driver status` never start the daemon or the driver. `reload` and `quit` require a running daemon. `presets` and `profiles` do not start one. `profiles` reads the config file.

`aimborder driver calibrate` starts the daemon if it is not running, because the daemon has to hide the border while calibration draws its own frame. The other driver commands talk to the daemon when it is already up, and act on their own when it is not. Recoil commands do not start the daemon.

`--save` writes the live change into `config.toml`. If a profile is active, the change is stored on that profile. The saved file is plain TOML and does not keep the comments from `config init`.

`RUST_LOG=aimborder=info` prints the socket path and watcher messages. The default level is `warn`.

### Status

Plain `aimborder status` prints:

```text
running: true or false
visible: true or false
aspect: 16:9 or 4:3
preset: a preset name, or -
profile: a profile name, or -
monitor: focused, all, or an output name
primary_color, primary_width
outer_enabled, outer_color, outer_width
image_path, or -
auto_enabled, auto_matched
presets: the six built-in names
profiles: names from the config file
driver: stopped, running, calibrating, or unavailable
driver_autostart: true or false
driver_recoil: on, off, or unknown
driver_recoil_p2: on, off, or unknown
driver_message: present when there is something to say
```

A stopped daemon reports `running: false` and `visible: false`, and still fills the driver lines from the config file and the process list.

`aimborder status --json` prints the same report as pretty JSON. `driver` is an object with `state`, `autostart`, `message`, `recoil`, and `recoil_p2`. `recoil` and `recoil_p2` are JSON `true`, `false`, or `null`. `null` means the driver config could not be read, and for player 2 it also means `EnableRecoilP2` is absent. The Lightgun panel treats a missing or null recoil field as "this build does not offer that switch."

## Configuration

```sh
aimborder config init
aimborder config path
```

Unknown keys are rejected. A file larger than 256 KiB is rejected. A missing file uses the defaults below.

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

### Configuration reference

| Key | Default | What it does |
| --- | --- | --- |
| `monitor` | `focused` | `focused`, `all`, or an exact Wayland output name such as `DP-1` or `eDP-1`. |
| `start_delay_ms` | `0` | Wait before the surfaces are mapped. `aimborder hide` during the wait cancels it. Values above `3600000` (one hour) are rejected. |
| `image_path` | unset | PNG used instead of the generated border. Also `aimborder set --image PATH`. Clear it with `--clear-image`. |
| `primary.enabled` | `true` | Draw the inner band. There is no CLI flag for this; edit the file and `aimborder reload`, or apply a preset. |
| `primary.color` | `#FFFFFF` | `#RRGGBB` or `#RRGGBBAA`. CLI: `--primary-color`. |
| `primary.width_percent` | `2.0` | Percent of output height. Clamped to `0.1..=25` and rounded to four decimal places. CLI: `--primary-width`. |
| `outer.enabled` | `true` | Draw the outer band. CLI: `--outer-enabled`. |
| `outer.color` | `#000000` | CLI: `--outer-color`. |
| `outer.width_percent` | `3.0` | Clamped to `0..=25`. CLI: `--outer-width`. |
| `aspect.mode` | `16:9` | `16:9` or `4:3`. CLI: `--aspect`. |
| `aspect.sidebar_color` | `#000000` | Side bars in 4:3 mode. CLI: `--sidebar-color`. |
| `auto.enabled` | `false` | Per-game show and hide. CLI: `--auto`. |
| `auto.poll_interval_ms` | `1000` | Clamped to `100..=60000` when the file is loaded. |
| `auto.rules` | none | Up to 64 rules. See [Auto show and hide](#auto-show-and-hide). |
| `profiles.<name>` | none | Up to 64 named overrides. The name `default` is reserved. |
| `driver.path` | unset | Folder that contains `LightgunMono.exe`. A leading `~/` is expanded. Absolute paths are accepted. `~other` and relative paths are rejected. |
| `driver.autostart` | `false` | When auto-show turns the border on, start the driver if it is not already running. CLI: `aimborder driver autostart on\|off`. |

A PNG must be a regular file, not a symlink, of at most 32 MiB. The decoded image must be at most 16384 pixels on a side and at most 256 MiB of pixels. The image path must be valid UTF-8.

Profile and rule names are at most 128 characters. `aimborder profile default` clears the active profile and returns to the base file. An active preset is drawn on top of the base config or the active profile. It does not clear a custom PNG.

`aimborder driver autostart` rewrites only the `autostart` line. Other settings and comments stay in place. A missing config file is created from the commented default. When the daemon is already running, that command updates the auto-start flag only. Unsaved border settings stay in memory, and a visible border stays visible. `aimborder reload` reloads the whole file.

## Presets and aspect

<img src="assets/aspect-ratios.png" width="800" alt="AimBorder in a full-screen 16:9 layout and a centered 4:3 layout with side bars">

| Name | Primary | Outer |
| --- | --- | --- |
| `default` | `#FFFFFF` 2.0% | `#000000` 3.0% |
| `blue` | `#00FFFF` 2.5% | `#000000` 2.5% |
| `big` | `#FFFFFF` 3.5% | `#000000` 3.5% |
| `thin-no-outer` | `#FFFFFF` 1.2% | off |
| `thin-with-outer` | `#FFFFFF` 1.2% | `#000000` 2.0% |
| `evening` | `#B0B0B0` 1.2% | `#000000` 2.0% |

```sh
aimborder presets
aimborder preset big
aimborder set --aspect 4:3 --save
```

Preset names are matched without regard to case. `aimborder preset` applies the preset and shows the border.

The white inner band is what the camera locks onto. The black outer band gives that white edge something dark to sit against, which matters on a bright scene that runs into the bezel. If the camera cannot see the white band, see [the gun cannot see the border](#the-gun-cannot-see-the-border).

## Monitors

`monitor = "focused"` follows the monitor Hyprland reports as focused (`j/monitors` on `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`). Until that answer arrives, the output with the lowest id is used. `all` covers every output. A name such as `eDP-1` or `DP-1` must match the Wayland output name exactly. A name that matches nothing maps no border.

On a compositor that is not Hyprland, `focused` stays on the lowest output id, because there is no Hyprland socket to ask.

## Auto show and hide

Set `[auto] enabled = true` and add one or more `[[auto.rules]]`. A rule matches when every field it sets matches. An empty pattern does not match. Text is a case-insensitive substring, or a simple `*` glob when the pattern contains a star. `process` is compared with `/proc/<pid>/comm`, the command line, and the command's file name.

On Hyprland, AimBorder watches `.socket2.sock` for window open, close, and title events, and reads `j/clients` for the current window list. Process rules, and sessions without Hyprland, also scan `/proc`.

When a rule matches, its optional `preset`, `profile`, and `delay_ms` are applied and the border is shown. `delay_ms` overrides `start_delay_ms` for that show. When the last matching window or process is gone, the border is hidden only if auto-show was what displayed it. A border you showed by hand stays up until that game closes and a later match starts.

With `[driver] autostart = true`, that show also starts the driver once if it is not already running. A failed start is reported and leaves the border as it is. Closing the game does not stop the driver.

## Lightgun driver

AimBorder can start, stop, and calibrate the Linux build of the Sinden Lightgun software. It does not include that software. Download it from [Sinden](https://www.sindenlightgun.com/). The [Linux and Unix guide](https://www.sindenwiki.org/wiki/Linux_Unix_Guide) is the upstream description of `LightgunMono.exe` and Mono.

```toml
[driver]
# path = "~/Games/SindenLightgun/Lightgun"
autostart = false
```

`path` is only the folder. The interpreter, the program name, and the arguments stay fixed.

When `path` is unset, AimBorder looks only at the top level of `~/Games` for real directories whose names start with `SindenLightgun`. Symlinks are skipped. Inside each of those, it searches child directories with the same prefix first, in name order, and then the directory itself. In each folder it looks for `LightgunMono.exe` in this order on x86_64:

1. `PCversion/Standard/Lightgun`
2. `PCversion/Ubuntu_Version22_04_Beta/LightgunUbuntu_22_04`
3. `SteamdeckVersion/Lightgun`
4. `ARMversion/Pi5/Lightgun`
5. `ARMversion/Pi/Lightgun`
6. `Lightgun`
7. the directory itself

On aarch64 the Pi layouts are tried first, then the PC layouts, then `Lightgun`, then the directory itself. It does not follow symlinks and it does not scan the rest of your games. More than 32 matching folders is an error. Several releases that each contain the driver are reported as ambiguous until you set `path`. A `path` you set is used as written: a missing folder, a symlink, or a folder without `LightgunMono.exe` fails and does not fall back to `~/Games`.

```sh
aimborder driver start
aimborder driver status
aimborder driver stop
```

`driver start` starts the driver when no matching copy is already running. A second start, including two starts at the same time, does not create another process. `driver stop` signals only a process whose command line, working directory, and user id match that driver. It sends `SIGTERM`, waits up to half a second, and sends `SIGKILL` only if that same process is still there. It does not use the driver's bundled stop script, and it does not signal unrelated `mono` processes.

The log is `$XDG_STATE_HOME/aimborder/driver.log`, or `~/.local/state/aimborder/driver.log`. On start, a log larger than 2 MiB is rotated to `driver.log.1`. The driver operation lock is `$XDG_RUNTIME_DIR/aimborder-driver.lock`. Leave that file in place while a command is running.

### Recoil, player 1 and player 2

Both switches edit one digit in `LightgunMono.exe.config` in the driver folder. The rest of the file stays byte for byte, including comments. A symlink is left untouched. The file must be a regular file of at most 1 MiB.

```sh
aimborder driver recoil on
aimborder driver recoil off
aimborder driver recoil status

aimborder driver recoil-p2 on
aimborder driver recoil-p2 off
aimborder driver recoil-p2 toggle
aimborder driver recoil-p2 status
```

`recoil` sets player 1 `EnableRecoil` to `1` or `0`. `EnableRecoilP2` stays as it is. `recoil-p2` sets player 2 `EnableRecoilP2` the same way. `toggle` flips that one digit. Player 1 `EnableRecoil` stays as it is. A missing `EnableRecoilP2` is left missing: `recoil-p2 status` errors, and `aimborder status --json` reports `driver.recoil_p2` as `null`.

When the normal driver is already running, AimBorder restarts it so the new digit is read. The command prints `on` or `off`, then `driver restarted` on the next line. A stopped driver stays stopped, and the command prints only `on` or `off`. Calibration is left alone. These commands do not start the daemon. When the daemon is already running, the change goes through it.

Recoil here is the solenoid in the gun, which the driver fires for a shot it considers on the tracked picture. Turning the key on does not produce a kick when the camera cannot see the border. That symptom is [below](#the-gun-cannot-see-the-border).

The Lightgun panel shows **P1 Recoil** and **P2 Recoil** side by side when status reports both booleans. P1 calls `aimborder driver recoil`. P2 calls `aimborder driver recoil-p2`.

### Calibration

```sh
aimborder driver calibrate
```

The command returns as soon as the daemon has taken over. The daemon hides AimBorder's border while calibration runs, because the calibration window draws its own border, and puts the previous border back when calibration exits, fails to launch, crashes, is stopped, or the daemon shuts down. A visible border comes back with the same aspect and settings. A hidden border stays hidden. Auto-show does not map the border over the calibration window.

If the normal driver was running, AimBorder stops it, runs `mono LightgunMono.exe sdl`, and starts the normal driver again afterwards. If it was already stopped, it stays stopped. `aimborder driver stop` during calibration leaves it stopped. A second calibrate request does not start another copy.

While calibration is running, `aimborder driver status` says `calibrating`. The message is `Calibration is running. Hold the lightgun's D-pad left, then move the cursor to the bottom right.`

### Driver auto-start

```sh
aimborder driver autostart on
aimborder driver autostart off
```

This writes `[driver] autostart` and prints `driver auto-start on` or `driver auto-start off`. It does not start the daemon or the driver by itself. Auto-start runs only when per-game auto-show is what turns the border on.

## Hyprland, while the border is shown

These three behaviors run only in a Hyprland session. AimBorder treats the session as Hyprland when `HYPRLAND_INSTANCE_SIGNATURE` is set and `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` is a real socket. A `hyprctl` binary on disk is not enough. On any other desktop they do nothing and log nothing. AimBorder does not edit Hyprland config files. Changes go through the command socket and disappear when Hyprland reloads, which AimBorder notices and reapplies while the border is still up.

### Edge resize

Showing the border reads `general:resize_on_border`. When that value is on, AimBorder writes it to `$XDG_STATE_HOME/aimborder/hypr-resize.json` (mode `0600`) and then turns it off, so a lightgun trigger near the screen edge does not grab the window border. The file names the Hyprland instance. Hiding the border, quitting, or `SIGINT` / `SIGTERM` puts the saved value back only when the live value is still off. If you changed it in the meantime, AimBorder leaves your value. A second show while the border stays visible does not overwrite the saved original. If the read or the save fails, the setting is left alone.

A crash, including `SIGKILL`, leaves the file. The next start, or `aimborder hide` when the daemon is not running, restores it for that same Hyprland instance and ignores a file from a different one. When the setting was already off, it stays off and no file is written.

### Fullscreen

Showing the border fullscreens one game window by address with an explicit set (`dispatch hl.dsp.window.fullscreen` with `action = "set"`), never a toggle. A window that is already fullscreen (Hyprland fullscreen mode 2) is left alone. The choice is the focused window when it is a known game, or an XWayland window that covers at least nine tenths of the monitor the border is on. Known games are a class of `steam_app_` plus digits, `steam_proton`, a Hyprland `game` tag, or an auto rule, even when auto-show is off. A focused terminal, browser, launcher, or small dialog is not fullscreened, and AimBorder does not reach behind it for a different game. If the game's class arrives late, AimBorder retries five times, 400 ms apart, and also watches new and focused windows while the border stays up. A window it has already handled is not set again. Hiding the border leaves the game fullscreen.

### Panel icon cutout

A companion can publish icon rectangles under `$XDG_RUNTIME_DIR/aimborder/markers/<monitor>.json`. While the border is shown and at least one live marker exists, AimBorder reads the cursor from the Hyprland socket. When the pointer comes within 64 logical pixels of a marker, it cuts a hole in the border there: the icon rectangle becomes transparent, two physical pixels outside it are white, and one physical pixel outside that is black. Generated borders and PNG borders both get the hole. Coordinates in the file are global logical pixels. The buffer is physical pixels, using the output's logical origin and scale. With no marker files, or no cursor source, nothing is drawn and nothing is logged.

```sh
aimborder marker set --monitor DP-1 --x 1800 --y 0 --width 32 --height 24 --pid 1000
aimborder marker clear --monitor DP-1
```

`x` and `y` may be negative, from -100000 to 100000, for a monitor left of or above the origin. Width and height are from 1 to 512. The pid must be a running user process other than pid 1. The file is JSON version `1`, mode `0600`, and at most 1024 bytes. At most 16 live markers are used. A dead pid is removed on the next read. A file AimBorder cannot parse is skipped and left in place. These commands only write or remove those files. They do not start the daemon. The monitor name is at most 64 characters and may contain letters, digits, `.`, `_`, `-`, and `:`.

The Lightgun panel publishes its own icon this way. You do not need to call `marker set` by hand for that.

## Keybind

Add this yourself if you want a key. AimBorder does not edit Hyprland or Omarchy config:

```
bind = ALT, B, exec, aimborder cycle
```

## systemd user service

`contrib/aimborder.service` runs the daemon as part of the graphical session. It is not installed by building this repository.

```sh
mkdir -p ~/.config/systemd/user
cp contrib/aimborder.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now aimborder.service
```

`ExecStart` is `%h/.local/bin/aimborder daemon`. Install the binary there first. The unit is `PartOf=graphical-session.target` and restarts on failure after one second. The driver is not tied to this unit. Stopping the daemon leaves a running driver running.

## Control socket

Clients talk to `$XDG_RUNTIME_DIR/aimborder.sock` (mode `0600`). The socket directory must be a real directory owned by you and not group or world writable. Messages are one JSON object per line, limited to 8 KiB, with a 2 second timeout. The daemon itself is given 2 seconds to publish the socket after a client starts it.

## One player

This is one working arrangement for a single Sinden Lightgun and a fullscreen game. Paths are samples. Use the folders on your machine. A Wine or Proton game that aims with raw input needs the relative-mouse step. RetroArch, MAME, and other native programs that already read the absolute device need the border and the driver. Skip the relative-mouse step for those.

1. Install the Linux driver from [Sinden](https://www.sindenlightgun.com/) yourself ([Linux notes](https://www.sindenwiki.org/wiki/Linux_Unix_Guide)). Point `[driver] path` at the folder that contains `LightgunMono.exe`, or leave `path` unset and put that release under `~/Games` with a name that starts with `SindenLightgun`. A sample path is `~/Games/SindenLightgun/Lightgun`.

2. Show the border and start the driver:

   ```sh
   aimborder config init
   aimborder driver start
   aimborder show
   aimborder driver calibrate
   ```

   Calibrate with the border hidden, which `driver calibrate` does for you. After it finishes, `aimborder status` should show `visible: true` and `driver: running`.

3. For a Wine or Proton game that aims with raw input, start relative mouse mode before the game:

   ```sh
   lightgun-relmouse mode relmouse
   ```

   That grabs the absolute gun and publishes one relative virtual mouse named `Lightgun Relative Mouse`. Install lightgun-relmouse from <https://github.com/07dcolem/lightgun-relmouse>. Leave it off for a native emulator that wants the absolute device.

4. Run a Wine or Proton game on XWayland. Leave Proton's native Wayland driver off. In the Wine prefix, turn off the pointer grab. Sample prefix `~/Games/Heroic/Prefixes/MyGame`:

   ```sh
   WINEPREFIX=~/Games/Heroic/Prefixes/MyGame \
     wine reg add 'HKCU\Software\Wine\X11 Driver' /v GrabPointer /t REG_SZ /d N /f
   WINEPREFIX=~/Games/Heroic/Prefixes/MyGame \
     wine reg add 'HKCU\Software\Wine\X11 Driver' /v GrabFullscreen /t REG_SZ /d N /f
   ```

   `GrabPointer=N` stops Wine from confining the pointer. `GrabFullscreen=N` stops the fullscreen grab that pins the cursor in a corner.

5. Optional: show the border when the game is open. Match the title, class, or process Hyprland actually reports. A native emulator can match the process:

   ```toml
   [auto]
   enabled = true

   [[auto.rules]]
   name = "RetroArch"
   window_class = "retroarch"
   process = "retroarch"
   ```

   A Proton or Wine game can match the window title instead. Use the title your compositor reports:

   ```toml
   [[auto.rules]]
   name = "My game"
   window_title = "My Game"
   ```

   With `[driver] autostart = true`, that show also starts the driver if it is not already running.

6. Player 1 recoil, if you want the solenoid:

   ```sh
   aimborder driver recoil on
   ```

AimBorder fullscreens a focused game window whose class is `steam_app_` plus digits, `steam_proton`, or a Hyprland `game` tag, and any window an auto rule matches. Match the class your compositor reports. The class is not hardcoded to one game.

The optional panel at <https://github.com/07dcolem/omarchy-lightgun> does the same border, driver, recoil, and `lightgun-relmouse mode relmouse` steps from the bar. It calls `aimborder`. It does not replace this program.

## Two players

Two Sinden lightguns share one border. They do not share one mouse. Wine and Proton give the process one mouse position, so the second gun has to show up as its own virtual gamepad. lightgun-relmouse `gamepad2p` publishes one uinput pad per gun. The game has to aim each player from a gamepad. AimBorder does not place crosshairs.

1. Do the driver, border, calibration, and XWayland steps from [One player](#one-player). Plug in both guns before you start the input mode. You still show one border. Skip `lightgun-relmouse mode relmouse`. `relmouse` and `gamepad2p` are different modes, and `mode` switches a running converter.

2. Start two virtual gamepads instead of the relative mouse. Do not run both modes at once.

   ```sh
   lightgun-relmouse mode gamepad2p
   ```

   Player 1 is a uinput pad named `Lightgun Gamepad P1`. Player 2 is `Lightgun Gamepad P2`. Aim is the right stick. The left stick stays centered so a menu bound to it does not scroll. By default, player 1 matches USB `16c0:0f38` and then the older `16c0:0f01`. Player 2 matches `16c0:0f39` and then `16c0:0f02`. A lone `0f39` gun stays on player 2. The details and the config keys are in the [lightgun-relmouse](https://github.com/07dcolem/lightgun-relmouse) README.

3. In the game, assign each player to its pad and aim from that pad's right stick. A title that only reads the Windows mouse cannot see the second gun. A native emulator that already reads the absolute device, such as RetroArch or MAME, should not use this mode. Leave lightgun-relmouse off so the emulator still sees the real gun.

4. Recoil is per player. Player 1 and player 2 are independent:

   ```sh
   aimborder driver recoil on
   aimborder driver recoil-p2 on
   aimborder status
   ```

   `driver_recoil` and `driver_recoil_p2` should both print `on`. Each command restarts a running normal driver so that gun's solenoid setting is picked up. Turning one off does not change the other.

5. The driver's own off-screen reload switches live in `LightgunMono.exe.config` as `OffscreenReload` and `OffscreenReloadP2`. AimBorder never writes those keys. A game or a mod may tell you to set them so an intentional off-screen trigger becomes a reload. If every trigger is a reload, including shots aimed at the picture, the camera may have lost the border. See [the gun cannot see the border](#the-gun-cannot-see-the-border). That is separate from the recoil keys.

The Lightgun panel's **2P Gamepads** button runs `lightgun-relmouse mode gamepad2p`. **P1 Recoil** and **P2 Recoil** call the two recoil commands above.

## Troubleshooting

### The gun cannot see the border

The trigger reloads, there is no solenoid kick, and the cursor sits off in a corner or off the picture. This can happen when the camera has lost the white frame. The Linux driver then treats the aim as off the screen. Lightgun games often treat an off-screen shot as a reload, and the driver does not fire recoil for a shot it considers off the tracked picture. `aimborder driver recoil on` does not fix a camera that cannot see the frame. The key only allows a kick when the camera can already see it.

Check, in order:

1. `aimborder status` prints `visible: true`. `visible: false` means the overlay is not mapped. `aimborder show` maps it again. Hiding the border on purpose removes the surfaces so the compositor can direct-scan the game.
2. The border is on the monitor the gun is facing. `monitor: focused` follows Hyprland's focused output, which may not be the television. Set `monitor` to that output's name, or use `all`.
3. The inner band is white and wide enough to see. The default is `#FFFFFF` at 2% of the screen height, with a black outer band at 3%. A thin band, a dark primary color, or `primary.enabled = false` gives the camera nothing to lock. `aimborder preset big` uses 3.5% white and 3.5% black. `aimborder preset default` restores the usual frame.
4. A custom PNG is not covering the center with opaque pixels, and its border is actually white. Clear it with `aimborder set --clear-image`.
5. The overlay is above the game. If the border disappears only while a game is fullscreen, the compositor may not be keeping the overlay layer above fullscreen surfaces. See the next symptom, and check which compositor you are running.
6. Calibrate again with `aimborder driver calibrate` after the border is known to be visible. Calibration hides AimBorder's border while it runs and puts it back afterwards.
7. The lens is clear, and the room is not washing the white out. The black outer band is there so the white edge still reads against a bright scene.

Both guns read the same frame. If only one gun reloads on every trigger, a likely explanation is that this gun's camera cannot see the frame. Check that gun's aim, lens, and view of the border before you change recoil. Player 2 recoil is `aimborder driver recoil-p2`, a different switch from the camera losing the border.

### Device numbers changed after a reboot

`/dev/ttyACM0` becoming `/dev/ttyACM1`, or `/dev/input/event5` becoming `/dev/input/event7`, is normal. AimBorder does not remember the old path.

Stop the driver if it is still the process from before the replug, then start it again. The new start scans `/sys/class/tty` and claims the lowest `ttyACM` device whose USB id is `16c0:0f38`, `16c0:0f39`, `16c0:0f01`, or `16c0:0f02`. Confirm with `aimborder driver status` (`running`) and, if the cursor still dies when a game opens, read `~/.local/state/aimborder/driver.log`. A log line that says no Sinden lightgun was found on a `ttyACM` device means the scan saw none of those four ids. In that case the driver was still started, without a controlling terminal.

AimBorder does not open the mouse event node. If lightgun-relmouse was pinned to `device_path = "/dev/input/eventN"`, that path is stale after the reboot. Clear `device_path` and let it match vendor `16c0` and the product ids, or set the path to the node the kernel assigned this boot. With `device_path` unset, a running converter that loses the gun waits and grabs the new node when it appears. `lightgun-relmouse status` shows which device it holds.

### "Sinden mouse stops when game launches"

The driver can exit when the game starts, or the cursor can die as the game opens the USB port. This can happen when the Linux driver was started without a controlling terminal, and Wine's open of `ttyACM*` then hangs that session.

Check `aimborder driver status` after the game is open, and read `~/.local/state/aimborder/driver.log` if the cursor dies. Start the driver with `aimborder driver start`, or set `[driver] autostart = true` so auto-show does it. Confirm status says `running`. AimBorder claims only `ttyACM` devices with the four USB ids above. If no matching port is present, the log says so and the driver still starts, but then it has no terminal claim.

Stopping the driver with the vendor stop script, or with a bare `kill` of every `mono` process, is outside this wrapper. `aimborder driver stop` only signals a process it can identify as this driver.

A border the camera cannot see can look similar, because the pointer stops tracking. If `driver status` stays `running` and the cursor is stuck in a corner, use [the gun cannot see the border](#the-gun-cannot-see-the-border).

### "border hidden behind fullscreen game"

The overlay has to be on the `wlr-layer-shell` overlay layer. Hyprland 0.57 shows that layer above fullscreen Wayland and XWayland windows. If the border disappears only while a game is fullscreen, this can happen when the compositor is not keeping the overlay layer above fullscreen surfaces. Check which compositor you are running. GNOME (Mutter) and a bare X11 session cannot show this overlay at all.

`aimborder status` prints `visible: false` when the surfaces have been removed. `aimborder show` maps them again.

A PNG whose center is opaque also covers the game. The center of a custom frame has to be transparent.

### "lightgun moves the cursor but the crosshair doesn't move"

Also called "raw input ignores absolute mouse".

The desktop cursor follows the gun, and the game's crosshair does not. This can happen when the game aims from raw mouse motion and the Wine or Proton build only turns relative movement into that stream. The usual case is raw mouse motion, including in a Unity lightgun game. On the tested setup, GE-Proton11-5 on XWayland, an absolute lightgun moved the desktop cursor and the raw-input stream stayed empty. That game is named in the [example setup](#example-setup-the-house-of-the-dead-2-remake).

That setup did not turn the absolute motion into raw deltas. [Proton issue #10189](https://github.com/ValveSoftware/Proton/issues/10189) describes the related `winex11` valuator mix-up on XWayland. [Wine merge request 7429](https://gitlab.winehq.org/wine/wine/-/merge_requests/7429) (`winex11: Support absolute rawinput events and use window-relative coordinates`) was closed without being merged. Other games, and other Wine and Proton builds, were not part of this test.

For one gun, run `lightgun-relmouse mode relmouse` before the game. It grabs the absolute gun and emits a relative virtual mouse, which `winex11` can turn into raw deltas on that setup. Leave it off for RetroArch, MAME, and anything else that already reads the absolute device.

For two guns, a second relative mouse is still one Windows mouse. Use `lightgun-relmouse mode gamepad2p` and a game that aims from two gamepads. See [Two players](#two-players). That does not make `winex11` accept an absolute device.

### "pointer stuck at screen corners in Wine"

This can happen when Wine's Wayland driver, or the X11 driver's pointer grab, pins the cursor in a corner as soon as the game confines it. Run the game on XWayland, and set `GrabPointer` and `GrabFullscreen` to `N` under `HKCU\Software\Wine\X11 Driver`, as in the [one-player example](#one-player). If the cursor is still stuck, check that the game is on XWayland and that both registry values are `N`.

### "clicking near the screen edge resizes the game window"

This can happen when Hyprland's `general:resize_on_border` is on. That setting treats a press at the screen edge as a resize, and a lightgun trigger is that press. AimBorder turns the setting off while the border is visible and restores it on hide. If the window still resizes, check the live `general:resize_on_border` value. After a crash, run `aimborder hide` or start AimBorder again. Both paths restore the saved value for the same Hyprland instance. See [Edge resize](#edge-resize).

### "more than one lightgun driver was found"

This message means two directories under `~/Games` each contain `LightgunMono.exe`. Set `[driver] path` to the folder you want. AimBorder will not guess.

### Driver status says unavailable

`aimborder driver status` prints the reason in `driver_message`. The usual ones are no `LightgunMono.exe` under `~/Games`, a `path` that does not point at a real folder containing that file, `HOME` unset, or `/usr/bin/mono` missing or not executable. A config that cannot be read leaves recoil as `unknown` and can still report `stopped` or `running`.

## FAQ

**Does AimBorder include the Sinden driver?**
No. Install the Linux build from Sinden yourself. AimBorder only starts `LightgunMono.exe` from a folder you configure, or from a `SindenLightgun*` directory at the top of `~/Games`.

**Does the border eat clicks?**
No. The input region is empty, and the layer does not take the keyboard.

**Can I use the border without the driver wrapper?**
Yes. `aimborder show` never starts the driver. `aimborder driver start` never shows the border. Auto-start is the only path that starts the driver from a border show, and only when `[driver] autostart` is true and auto-show is what displayed the border.

**Does one border work for two guns?**
Yes. Both cameras read the same white frame. Two-player aim is a separate problem, solved by virtual gamepads in lightgun-relmouse and by the game, not by a second border.

**What is the difference between the two recoil commands?**
`aimborder driver recoil` writes player 1 `EnableRecoil`. `aimborder driver recoil-p2` writes player 2 `EnableRecoilP2`. Each leaves the other key alone. `recoil-p2` accepts `toggle`. `recoil` does not.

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

## Compatibility and limitations

| Piece | Written against | Elsewhere |
| --- | --- | --- |
| Compositor | Hyprland 0.57 | Sway, River, and Niri should render the border, because they implement `wlr-layer-shell`. The Hyprland helpers (auto IPC, edge resize, fullscreen, cursor hole) do nothing there. GNOME (Mutter) and X11 cannot show the overlay. |
| Desktop | Omarchy 4.6 | Other Hyprland setups use the same binary. The bar panel is a separate Omarchy plugin. |
| Windows games | GE-Proton11-5 on XWayland, for the game named in the [example setup](#example-setup-the-house-of-the-dead-2-remake) | Other games, and other Proton and Wine builds, were not part of that test. Native Wayland Wine is the wrong path for this border plus the pointer-grab workaround. |
| Sinden Linux software | V2.05 (`LightgunMono.exe` via `/usr/bin/mono`) | Other releases that still ship that executable in a known layout can be discovered. AimBorder does not pass `joystick` or `steam`. |
| Sinden firmware | 2.1, product ids `0f38`, `0f39`, `0f01`, `0f02` on vendor `16c0` | Other firmware is untested. AimBorder never writes firmware. |

Limits:

- One process, one driver folder. Two installed releases under `~/Games` are an error until you set `[driver] path`.
- One serial port is claimed, the lowest matching `ttyACM` index. All four product ids are eligible. AimBorder does not assign player 1 and player 2 by USB id.
- AimBorder edits only player 1 `EnableRecoil` and player 2 `EnableRecoilP2`, and only from `aimborder driver recoil` and `aimborder driver recoil-p2`. It does not edit off-screen reload or any other driver key.
- The driver is not stopped when a game closes.
- Fullscreen is Hyprland-only, one window, and it is not undone on hide.
- The edge-resize guard is Hyprland-only. It restores the value only when the live setting is still off and the instance signature matches.
- The icon hole is Hyprland-only, and only while a live marker file exists and the pointer is within 64 logical pixels.
- Custom PNG files are capped at 32 MiB on disk, 16384 pixels on a side, and 256 MiB decoded.
- `aimborder set --save` rewrites `config.toml` without the comments from `config init`.
- AimBorder does not edit Hyprland, Omarchy, Wine, or the game's files. Recoil is separate: `EnableRecoil` and `EnableRecoilP2` live in the Sinden driver config, `LightgunMono.exe.config`, and AimBorder writes them only when you run the recoil commands.

## Uninstall

Stop the driver first if you want it stopped. Removing the binary does not signal a driver that is already running.

```sh
aimborder driver stop
aimborder quit
```

If you enabled the user service:

```sh
systemctl --user disable --now aimborder.service
rm ~/.config/systemd/user/aimborder.service
systemctl --user daemon-reload
```

Remove the binary:

```sh
rm ~/.local/bin/aimborder
```

The config and state files are yours. Remove them only if you want the settings gone:

```sh
rm -f ~/.config/aimborder/config.toml
rm -f ~/.local/state/aimborder/driver.log ~/.local/state/aimborder/driver.log.1
rm -f ~/.local/state/aimborder/hypr-resize.json
```

If a crash left `general:resize_on_border` off, run `aimborder hide` before you delete the binary, or turn that Hyprland setting back on yourself. Deleting `hypr-resize.json` without restoring the setting leaves Hyprland as it is.

Uninstalling AimBorder does not remove the Linux driver from Sinden, Wine prefixes, lightgun-relmouse, the Lightgun panel, or a game mod you installed beside it. The socket and the driver lock live under `$XDG_RUNTIME_DIR` and disappear with the session.

## Example setup: THE HOUSE OF THE DEAD 2: Remake

This is the Windows game the Proton notes above were tested with: THE HOUSE OF THE DEAD 2: Remake, a Unity game, on GE-Proton11-5 and XWayland. Other games were not part of that test. Use the general border, driver, XWayland, `GrabPointer`, and `GrabFullscreen` steps in [One player](#one-player) and [Two players](#two-players).

The authoritative source for this title is [HOTD2 2P Lightgun](https://github.com/07dcolem/hotd2-remake-2p-lightgun). Follow that repository for menus, `MenuGuard`, controller assignment, and the mod's own config. AimBorder does not include the mod or [BepInEx](https://github.com/BepInEx/BepInEx).

House of the Dead Remake (the earlier remake, not THE HOUSE OF THE DEAD 2: Remake) is a different game. Its usual notes are on the [Sinden wiki page for that title](https://www.sindenwiki.org/wiki/The_House_of_the_Dead_Remake). Do not copy that plugin into the House of the Dead 2 folder. [HOTD2 Remake Lightgun Fix](https://github.com/Disc0-LightgunMad/HOTD2-Remake-Lightgun-Fix) by Disc0-LightgunMad is a separate aiming mod.

**One player.** Install BepInEx 5 for 64-bit Windows into the game folder, then HOTD2 2P Lightgun. Follow those projects' own install steps. Run `lightgun-relmouse mode relmouse` before the game. The mod's `Auto` mode uses the mouse when no gamepad is resolved, and `OnePlayerMouse` forces Player 1 onto the cursor.

Heroic has to load BepInEx's `winhttp` proxy. Set this environment variable for the game:

```text
WINEDLLOVERRIDES=winhttp=n,b
```

On Steam the same setting is a launch option: `WINEDLLOVERRIDES="winhttp=n,b" %command%`. BepInEx documents the override in [Running under Proton/Wine](https://docs.bepinex.dev/articles/advanced/proton_wine.html).

Optional auto-show. Match the title Hyprland actually reports:

```toml
[auto]
enabled = true

[[auto.rules]]
name = "House of the Dead 2 Remake"
window_title = "HOUSE OF THE DEAD 2"
```

**Two players.** Use the same border, driver, XWayland, and BepInEx steps. Plug in both guns, then `lightgun-relmouse mode gamepad2p`. The mod reads each pad's right stick as that player's aim. In the mod config, leave `Mode` at `Auto`, or set `TwoPlayerGamepad`. `Auto` prefers a resolved gamepad over the mouse. Player 2 never takes the mouse.

Player 1 and player 2 recoil stay the general commands, `aimborder driver recoil` and `aimborder driver recoil-p2`. The mod's notes set `OffscreenReload` and `OffscreenReloadP2` in `LightgunMono.exe.config` so an intentional off-screen trigger becomes a reload. AimBorder never writes those keys. If every trigger is a reload, including shots aimed at the picture, the camera may have lost the border. See [the gun cannot see the border](#the-gun-cannot-see-the-border).

## Related projects

- [lightgun-relmouse](https://github.com/07dcolem/lightgun-relmouse) converts an absolute lightgun mouse into a relative virtual mouse, or into one virtual uinput gamepad per player. Use `relmouse` for one gun in a Wine or Proton raw-input game. Use `gamepad2p` for two guns. Leave it off for emulators that read the absolute device.
- [Lightgun](https://github.com/07dcolem/omarchy-lightgun) is an optional Omarchy bar widget (`io.github.07dcolem.lightgun`). Left-click opens the panel, right-click toggles the border, middle-click cycles off, 16:9, 4:3, off. The panel calls `aimborder` for the border, presets, profiles, and the driver, including both recoil switches, and it publishes the bar-icon rectangle that AimBorder cuts out. It also switches lightgun-relmouse between off, 1P mouse, and 2P gamepads. It depends on AimBorder, lightgun-relmouse, or both. It does not install them or the driver, and it does not draw the border itself.
- [HOTD2 2P Lightgun](https://github.com/07dcolem/hotd2-remake-2p-lightgun) is an independent BepInEx 5 mod for THE HOUSE OF THE DEAD 2: Remake. It places each crosshair from absolute mouse or gamepad coordinates. The [example setup](#example-setup-the-house-of-the-dead-2-remake) points at it. It is not part of this repository.

Third-party tools. These are separate projects; follow their own install steps:

- [BepInEx](https://github.com/BepInEx/BepInEx) and [its Proton/Wine notes](https://docs.bepinex.dev/articles/advanced/proton_wine.html)
- [HOTD2 Remake Lightgun Fix](https://github.com/Disc0-LightgunMad/HOTD2-Remake-Lightgun-Fix) by Disc0-LightgunMad, a separate aiming mod
- [DemulShooter](https://github.com/argonlefou/DemulShooter) by argonlefou, for arcade emulators that need several lightguns

## Trademarks

AimBorder is an independent tool. The name Sinden Lightgun is used here so you can tell which hardware the border is for. AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology Ltd. It is not a Sinden product.

Sinden and Sinden Lightgun are trademarks of their owner. THE HOUSE OF THE DEAD is a trademark of SEGA. THE HOUSE OF THE DEAD 2: Remake is published by SEGA and developed by MegaPixel Studio. AimBorder is not affiliated with or endorsed by SEGA or MegaPixel Studio. The illustrations in this README are a generic scene, not game artwork.

All other trademarks belong to their respective owners, including Valve, Proton, GE-Proton, Steam, GOG, Heroic Games Launcher, Wine, Hyprland, and Omarchy.

The Linux driver, firmware, logos, and artwork from Sinden stay on [sindenlightgun.com](https://www.sindenlightgun.com/) and the [Sinden wiki](https://www.sindenwiki.org/wiki/Linux_Unix_Guide). This repository does not bundle or reproduce them. Game files stay with the game. You install those yourself.

## License

MIT. Copyright (c) 2026 Dylan Coleman. See [LICENSE](LICENSE).
