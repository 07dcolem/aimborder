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
aimborder reload
aimborder quit
aimborder config init [--force]
aimborder config path
```

`show`, `toggle`, `cycle`, `preset`, `profile`, and `set` start a detached daemon when one is not already running. `hide` does nothing successfully when the daemon is stopped. `status` never starts the daemon; a stopped daemon reports `running: false` and `visible: false`.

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
