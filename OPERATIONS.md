# VU1 operation

## Build and install

The crate `vu1ctl` builds the only binary: client commands, `vu1ctl daemon` and
sensor streaming. Its library holds the hub serial layer (`vu1ctl::serial`), the
daemon runtime, RPC and client (`vu1ctl::server`) and the application. Rust
1.100.0 is pinned. Typekin is a Git dependency on `master`; `Cargo.lock` records
its resolved revision. Checked construction and validation-aware deserialization
stay active in release builds. No Python, web UI, database or asynchronous
runtime is used.

```sh
rustup toolchain install 1.100.0 --profile minimal
cargo +1.100.0 build --manifest-path vu1/Cargo.toml --release --locked
install -Dm755 vu1/target/release/vu1ctl "$HOME/.local/bin/vu1ctl"
mkdir -p "$HOME/.local/share/bash-completion/completions"
vu1ctl completions bash > "$HOME/.local/share/bash-completion/completions/vu1ctl"
```

macOS (`install -D` is GNU-only; zsh is the default shell):

```sh
cargo +1.100.0 build --manifest-path vu1/Cargo.toml --release --locked
mkdir -p "$HOME/.local/bin" "$HOME/.config/vu1" "$HOME/.zfunc"
install -m755 vu1/target/release/vu1ctl "$HOME/.local/bin/vu1ctl"
vu1ctl completions zsh > "$HOME/.zfunc/_vu1ctl"
# ~/.zshrc: fpath=(~/.zfunc $fpath); autoload -Uz compinit; compinit
```

Linux and macOS system services: `vu1ctl install` writes a systemd unit or
LaunchDaemon that runs `vu1ctl sensors run` directly on the hub, and nothing
else; see [Linux and macOS system services](#linux-and-macos-system-services).

Windows (PowerShell): `vu1ctl install`, from a terminal opened with "Run as
administrator", copies the executable to `$env:ProgramFiles\vu1`, adds that to
the machine `Path`, creates the configuration and registers and starts the
service; see [Windows (SCM)](#windows-scm). Use the `vu1ctl-windows-x86_64.exe`
of a GitLab release, or build it:

```powershell
cargo +1.100.0 build --manifest-path vu1/Cargo.toml --release --locked
vu1\target\release\vu1ctl.exe install
vu1ctl completions powershell >> $PROFILE   # in a new terminal
```

Each GitLab release also links `vu1ctl-linux-x86_64`. Windows builds link the C
runtime statically (`.cargo/config.toml`), so no Visual C++ redistributable is
needed.

The `justfile` recipes are bash-only (no `windows-shell`); on Windows run `just`
from Git Bash. `just os-boundary` checks that OS-specific code stays in the `os`
modules (`src/os/`, `src/serial/os/`, `src/server/os/`); `just check-targets`
and `just clippy-targets` cross-check `x86_64-pc-windows-msvc` and
`aarch64-apple-darwin` without a linker.

`vu1ctl completions SHELL` prints live registration code for bash, zsh, fish,
elvish or powershell. All five shells complete configured dial UIDs in every
UID-taking position, as well as subcommands, flags and fixed values such as
colors, presets and stream fields. UID suggestions come from the current
`vu1.toml`, not from hardware: config edits appear on the next completion
without regenerating the script. Suggestions do not restrict which valid UIDs
the CLI accepts. The first `backlight` value also offers color names.

UID completion uses `--sensors-config PATH` for dial commands and
`sensors --config PATH` for sensor commands, matching the config each command
uses. Otherwise it uses the default sensor config path. Missing or malformed
files simply offer no UIDs; command, option and color completion still works.
Completion never contacts a target or opens a log file.

Keep `vu1ctl` on PATH. Source the generated script (for zsh, after `compinit`),
or save it in the shell's completion directory as above. For shell startup:

```sh
# ~/.bashrc
source <(vu1ctl completions bash)
# ~/.zshrc, after autoload -Uz compinit; compinit
source <(vu1ctl completions zsh)
```

```fish
# ~/.config/fish/config.fish, or save in completions/vu1ctl.fish
vu1ctl completions fish | source
```

```elvish
eval (vu1ctl completions elvish | slurp)
```

```powershell
vu1ctl completions powershell | Out-String | Invoke-Expression
```

These scripts invoke the binary on each completion. Bash and elvish display
values; zsh, fish and PowerShell can also display descriptions. Regenerate saved
scripts after upgrading the binary, because clap's dynamic completion protocol
is not stable across dependency upgrades. Config edits alone do not require
regeneration.

Select the actual hub's serial path in the copied config. Prefer a stable
`/dev/serial/by-id/` symlink. Missing/malformed configuration is a startup
error, not a request to bind all interfaces. The process needs hardware
permissions; no network credentials are required or accepted.

The default build does **not** compile TLS dependencies. Enable TLS explicitly
for remote TCP/HTTP or HTTPS clients:

```sh
cargo +1.100.0 build --manifest-path vu1/Cargo.toml --release --locked \
    --features tls
```

Without that feature, HTTPS and configured TLS/remote TCP binds are rejected.
With it, set absolute `tls_cert` and `tls_key` PEM paths. A non-loopback TCP
bind requires TLS. Certificates must match the hostname and chain to a trusted
root; clients validate the server certificate. Client certificates are not
required. TLS protects traffic, not hardware authorization:
**any peer that can connect can issue every operation on every dial**, including
calibration, provisioning, power and reset. Keep listeners loopback-bound unless
unrestricted remote hardware control is intentional.

## Run

The daemon reads the `[daemon]` table of `vu1.toml` (`examples/vu1.toml` lists
its keys and defaults) and needs `serial_port` there:

```toml
version = 1

[daemon]
serial_port = "/dev/serial/by-id/usb-FTDI_..."  # macOS /dev/cu.*, Windows COM3
```

```sh
vu1ctl daemon --config "$HOME/.config/vu1/vu1.toml" \
              --state-dir "$HOME/.local/state/vu1"
vu1ctl dial list
vu1ctl --json dial show 000102030405060708090a0b
```

User defaults follow `XDG_CONFIG_HOME` and `XDG_STATE_HOME`, falling back to
`~/.config/vu1` and `~/.local/state/vu1`, on Linux and macOS; Windows resolves
the known folders, so redirected profiles work:

| | User config dir | Machine config dir | State dir |
| --- | --- | --- | --- |
| Linux | `$XDG_CONFIG_HOME/vu1`, else `~/.config/vu1` | `/etc/vu1` | `$XDG_STATE_HOME/vu1`, else `~/.local/state/vu1` |
| macOS | same as Linux | `/Library/Application Support/vu1` | same as Linux |
| Windows | `%APPDATA%\vu1` | `%ProgramData%\vu1` | `%LOCALAPPDATA%\vu1\state` |

`vu1.toml` is looked up in the user config dir when it exists there, else in the
machine config dir, where `install` puts it. So without
`~/.config/vu1/vu1.toml`, `daemon`, `dial list`, `hub compare`, `sensors …` and
`-p` use `/etc/vu1/vu1.toml`, and writing it then needs root; create the user
file (or pass `--config`/`--sensors-config`) to keep your own. `--config` and
`--sensors-config` skip the lookup.

State never depends on the working directory. Each validated UID owns a
`dials/<uid>.toml` metadata file and image repository entry. Metadata/image
writes are serialized and atomically published per file, with fsync; there is no
cross-file transaction. Exclusive state and serial ownership prevent competing
daemons/direct clients from interfering. Do not edit state while the daemon owns
it.

Startup provisions the bus, discovers devices, merges persisted settings,
applies easing and explicitly initializes zero needle/off backlight. Dials that
lost power come back without a bus address; only provisioning reaches them, a
rescan cannot. The hub's own dial is always online, so startup provisions even
when dials are already listed; `startup_provision = false` turns this off.
Provisioning may take up to `serial_operation_timeout_ms` (10 s by default);
`vu1ctl daemon --provision-timeout-ms N` sets another bound, which
`startup_timeout_ms` still caps. The daemon logs when provisioning starts, with
that bound, and when it finishes, with how long it took. Direct mode startup
performs discovery only and never changes unrelated state. SIGINT/SIGTERM
(Ctrl+C, Ctrl+Break, console close, logoff and shutdown on Windows) stop network
admission, bound worker cleanup and send shutdown zero/off writes on the serial
owner; failed writes are errors, not successful physical shutdown claims.
Windows gives a console whose window is closed about 5 s before it kills the
process, so the zero/off writes may not finish; services are not affected (they
stop through the SCM, see below).

## Select one target

| `--target` / `-t` | Mode |
| --- | --- |
| Omitted | TCP RPC at `localhost:5340` only; as `-a` when the `[daemon]` table of `vu1.toml` sets `auto_serial = true` |
| `localhost:5340`, host/IP with optional port | TCP RPC; default port 5340 |
| `[::1]:5340` or bracketed IPv6 without port | TCP RPC |
| `http://localhost:5340` | HTTP commands and upgraded numeric streams |
| `https://HOST:5340` | Validated TLS; requires `tls` feature |
| `udp://localhost:5340` | Selected-dial streaming only |
| Existing Unix socket path | Unix RPC (Linux, macOS; `unix_socket` is rejected on Windows) |
| Existing serial/TTY character-device path or symlink | Direct embedded serial control (Linux, macOS) |
| macOS `/dev/cu.*` | Direct serial; use `cu.*`, not `tty.*`, which blocks on DCD |
| Windows `COM3` or `\\.\COM3` (case-insensitive) | Direct serial; `COMn` is never a hostname, `COM3:5340` is TCP |

Regular files, directories, non-TTY devices, missing path-shaped targets,
malformed addresses and invalid ports are usage errors. A failed connection
never falls back to a different transport. Omitting the target never scans USB,
unless `vu1.toml` asks for it (below). Direct access fails port-busy while the
daemon owns that port.

`-a` / `--auto-serial` replaces `--target` with explicit discovery: it
enumerates serial ports, selects the single attached VU1 hub (USB 0403:6015) and
uses direct mode, e.g. `vu1ctl -a dial list`. No hub or several hubs is an
error; select one with `-t PATH` instead. It cannot be combined with `-t`.

`auto_serial = true` in the `[daemon]` table of `vu1.toml` makes `-a` the
default of every command given neither `-t` nor `-a`, for setups without a
daemon; the file is the one the command reads (`sensors --config`, else
`--sensors-config`, else the user, else the machine config dir). `-t` still
selects any target. The CLI checks the table's keys and values but not what the
daemon needs, so it needs no `serial_port`; the daemon ignores the key. Without
the file, the table or the key, commands go to `localhost:5340`.

## Commands and delivery

```sh
vu1ctl hub scan        # rescan addressed dials and list them
vu1ctl hub compare     # rescan, compare with the [[dial]] entries of vu1.toml
vu1ctl hub provision   # address waiting dials, in rounds until none are added
vu1ctl hub reset
vu1ctl dial name UID 'CPU Load'
vu1ctl dial identify UID red
vu1ctl dial behavior UID responsive
vu1ctl dial easing get UID
vu1ctl dial easing set UID needle --step 5 --period-ms 50
vu1ctl dial set UID 50 --wait
vu1ctl dial backlight UID --red 255 --green 0 --blue 0 --wait
vu1ctl backlight UID red          # backlight only; a name or R,G,B
vu1ctl backlight yellow           # every online dial
vu1ctl -p dial set UID 50         # also keep it for `sensors run`
vu1ctl dial image set UID face.png --wait
vu1ctl dial image get UID --output face.png
vu1ctl dial image crc UID
```

Replace `UID` with the live dial's 24 hexadecimal characters. Names accept 3–30
ASCII letters, digits, spaces, hyphens and underscores. Needle percentage is
0–100; public RGB channels are 0–255. Invalid input is rejected before serial
I/O, never silently clamped or replaced with zero. Images must be PNG/JPEG,
200×144, within source/decode limits. Source CRC output includes existence; CRC
zero is not evidence that a file is absent. Byte comparison prevents CRC
collisions suppressing changed images. `--force` resends unchanged source bytes.

Every command that takes a `UID` also takes `-g`/`--global` instead, which runs
it for every online dial and reports each dial's outcome; a failure on any dial
fails the command after every dial was tried. With `--global`, `dial set` takes
just the percentage (`vu1ctl dial set -g 50`) and `dial image get` writes one
file per dial, `FILE-UID.png`. `dial stream` and `dial set --stdin` need a UID.

`vu1ctl backlight [UID] COLOR [--wait]` sets only the backlight: of one dial, or
without a UID of every online dial, reporting each dial's outcome like `-g`.
COLOR is a name, in any case, or `R,G,B` with each channel 0–255:

| Name | R,G,B |
| --- | --- |
| `off`, `black` | 0,0,0 |
| `white` | 255,255,255 |
| `red` | 255,0,0 |
| `green` | 0,255,0 |
| `blue` | 0,0,255 |
| `yellow` | 255,255,0 |
| `cyan` | 0,255,255 |
| `magenta` | 255,0,255 |
| `orange` | 255,128,0 |
| `purple` | 128,0,255 |

The names also work for `sensors backlight --fixed`, `--fallback` and
`--rule UP_TO=COLOR` (`--rule 60=green`); `vu1.toml` always stores the numbers.
Shell completion offers them.

**Keeping a setting with `-p`.** A dial forgets what it was sent once
`sensors run` sends something else or the dial restarts. `-p`/`--persist`,
before or after the command, also saves what the command sends to `vu1.toml`
(`--sensors-config PATH` picks another file; `sensors` commands keep their own
`--config`), where `sensors run` applies it, a running one within a tick:

| Command | With `-p` and a UID | With `-p` and no UID / `-g` |
| --- | --- | --- |
| `backlight [UID] COLOR` | the dial's own `backlight = "fixed"` and `fixed` | `default_backlight` |
| `dial backlight UID\|-g` | the same | `default_backlight` |
| `dial set UID\|-g PERCENT` | the dial's own `value` | `default_value` |
| `dial reset --value/--red/--green/--blue` | the value and/or colour it sends (not `--image`) | the same, as defaults |
| `sensors …` | always write the file; `-p` changes nothing | the same |
| anything else, including `dial set --stdin`, `dial stream`, `identify`, `image set` and `easing` | ignored | ignored |

The result carries `"persisted": PATH` only when something was saved, so an
ignored `-p` shows. The file is saved before anything is sent: an unreadable
`vu1.toml` stops the command, and `dial set UID 50 -p` on a dial bound to a
sensor, command or file fails with "dial UID is bound to …; unbind it first"
without moving the needle. A default does not replace a dial's own setting:
after `dial set -g 50 -p` every dial shows 50 now, but under `sensors run` a
dial with its own `value` or an input goes back to that, and
`backlight yellow -p` leaves dials with their own `backlight` (`"none"`
included) to it.

`--forget` removes what `-p` saves and sends nothing: `backlight --forget` and
`dial set -g --forget` drop `default_backlight` and `default_value`,
`backlight UID --forget` (or `dial backlight UID --forget`) sets that dial back
to inheriting the default colour, and `dial set UID --forget` drops its `value`.
A dial entry left with nothing of its own is removed. `--forget` takes no colour
or percentage, and other commands, and `-p` with it, are usage errors.

Needle, backlight and image writes return an admitted generation. `--wait` waits
for delivered/superseded/failed or the client's deadline. A client timeout does
not cancel a hardware operation. Raw writes, calibration, hardware metadata,
RX-buffer and easing queries await validated serial replies. `server status`
reports daemon/controller health. Composite identify/behavior operations report
partial failure; separate firmware commands cannot be atomic.

`dial reset UID` is software reapplication, **not a per-dial hardware reboot**.
Only `hub reset` requests bus hardware reset. Failed reset does not clear
confirmed state. Identify selects red/green/blue at full intensity with the
needle at 50; off requests all channels and needle 0, without implicit
restoration. Presets are responsive (20/50,20/50), balanced (5/50,10/50), smooth
(1/50,5/50), in needle step/period and backlight step/period order.

In direct mode, stored names, source-image get/CRC and daemon status are usage
errors. `dial image set` sends the local file every time without daemon
persistence. `dial reset` requires explicit `--value`, RGB options or `--image`;
it cannot recover another process's desired state. One-shot writes always wait
for delivery, so `--wait` is redundant.

## Numeric telemetry

```sh
printf '0\n50\n100\n' | vu1ctl dial set UID --stdin
printf '0\n50\n100\n' | vu1ctl dial stream UID --stdin --delimiter 255
printf '0\n128\n255\n' | vu1ctl -t udp://localhost:5340 \
    dial stream UID --stdin --field red --encoding decimal
printf '0\n50\n100\n' | vu1ctl -t /dev/ttyUSB0 dial stream UID --stdin
```

Stdin is newline-separated validated numbers. Network streaming negotiates one
UID/field once, then sends numbers with the agreed delimiter, not JSON per
sample. Unsent samples coalesce. Reliable EOF drains the final admitted complete
number within its delivery deadline; incomplete frames are not applied. Direct
stdin retains serial ownership and waits for the latest pending generation.

Needle defaults binary/255; RGB fields default decimal/255. Delimiters must
represent the full selected numeric domain without collision. Overlong frames
resynchronize; 1000 consecutive non-delimiter bytes close/evict a session.
Liveness and hardware delivery are separate. Easing/calibration/reset/power-off,
disappearance, unverifiable refresh and shutdown invalidate affected streams;
name/image updates do not. Inspect stream status over the separate control path,
never by expecting JSON embedded in a numeric stream.

TCP/HTTP and UDP default to loopback port 5340; omitted `udp_bind` inherits the
TCP address/port. UDP has no TLS and is best-effort, without sequencing or
reliable per-sample ACK. Explicit non-loopback UDP exposure permits injection,
spoofing and unrestricted control; `allow_remote_udp=true` is required and does
not authenticate endpoints. Lost/reordered packets and finish replies leave
uncertain sender-delivery outcomes. No TCP fallback occurs.

## Hardware sensors

`vu1ctl sensors` streams hardware sensor readings, command output or file
content to dials: each bound dial's needle shows one reading scaled between a
minimum and a maximum, and its backlight can follow colour rules. Every sensor
source produces the same identifiers, `CHIP/SUBFEATURE` such as
`k10temp-pci-00c3/temp1_input`. Each OS offers its own sources; the first one
listed for it is its default:

| `source` | OS | Reads | Notes |
| --- | --- | --- | --- |
| `sensors` (default) | Linux | `sensors -j` from lm-sensors | Matches `sensors` output, including `label`, `compute` and `ignore` from `/etc/sensors3.conf` and `/etc/sensors.d`; needs lm-sensors installed |
| `hwmon` | Linux | `/sys/class/hwmon` directly | No lm-sensors needed, and each tick reads only the bound files; `sensors.conf` statements are not applied, so labels and some Super I/O voltages differ from `sensors` |
| `smc` (default) | macOS | AppleSMC keys through IOKit, unprivileged; Intel and Apple Silicon | Chip `smc`, `temp<n>_input`/`fan<n>_input` numbered in sorted key order, label = key plus description (`TC0P CPU proximity`) |
| `windows` (default) | Windows | CPU package temperature and power through [PawnIO](https://pawnio.eu); GPU temperature and fan through the WDDM driver (D3DKMT, as Task Manager); NVMe and SATA drive temperatures; ACPI thermal zones | Chips named after the Linux drivers reading the same values: `coretemp-pawnio-<package>` (`Package id N`), `k10temp-pawnio-0` (`Tctl`, `Tdie` on offset Zen 1 parts), `rapl-pawnio-<package>/power1_input`, `d3dkmt-pci-<BBDF>` (label = adapter), `nvme-disk-<n>` (`Composite`, `Sensor N`), `drivetemp-disk-<n>` (label = model), `acpitz-acpi-0` (label = zone) |
| `lhm` | Windows | LibreHardwareMonitor's web server JSON at `lhm_url` (default `http://127.0.0.1:8085/data.json`) | Chip from the hardware id (`/amdcpu/0` → `lhm-amdcpu-0`), label = LHM sensor name |

`windows` reads CPU temperature and power only with PawnIO installed (by
`vu1ctl install --with-pawnio`, or its setup from pawnio.eu, which
LibreHardwareMonitor also uses): Intel from Sandy Bridge on, and AMD Zen 1 to 5,
whose Tctl is read for the first package only. vu1ctl ships no part of PawnIO:
it loads PawnIO's signed IntelMSR or AMDFamily17 module, which `install` (or the
first elevated use) downloads in process over HTTPS from the PawnIO.Modules
0.2.12 release (or the one `install --pawnio-modules-version` picks), checks
against its SHA-256 and keeps in `%ProgramFiles%\vu1\pawnio`, where only
administrators may write, and uses from there as it is (LGPL-2.1-or-later,
source at <https://github.com/namazso/PawnIO.Modules>); a failed download is
tried again after 10 minutes. PawnIO opens only for SYSTEM and elevated
administrators; elsewhere the CPU readings are listed without values, so presets
and `bind` still find them for the service, and a warning says why. GPUs need a
WDDM 2.4 driver (Windows 10 1803); drives are opened only while read, and `run`
reads only the drives bound. ACPI thermal zones come from the
`Thermal Zone Information` counters, which need no administrator (the WMI class
does); they are the firmware's zones, rarely the CPU die, so no preset uses
them. Motherboard (Super I/O) fans and voltages need `lhm`.

For `lhm`, run LibreHardwareMonitor and enable Options → Remote Web Server; keep
it on loopback (it is unauthenticated). `sensors_command` and `sysfs_root` are
accepted only on Linux and `lhm_url` only on Windows; setting them, or a
`source`, that the OS does not offer is a configuration error naming what it
accepts.

```sh
vu1ctl sensors list                # measurements; --all adds limits and alarms
vu1ctl sensors --source hwmon list
vu1ctl sensors init cpu-temp,gpu-temp,pump-speed,net-in,net-out  # vu1.toml order, then bus order
vu1ctl sensors init cpu-temp,-,fan-speed=nct6687-isa-0a20/fan3_input,net-out=wlan0
vu1ctl sensors presets            # each preset, its range and what it finds here
vu1ctl sensors preset UID cpu-temp  # input, range and face in one go
vu1ctl sensors preset UID net-out --interface wlan0  # transmit rate of wlan0
vu1ctl sensors preset UID net-in --interface 'enp*'  # enp* interfaces added up
vu1ctl sensors preset cpu cpu-load  # the dial whose entry is named cpu
vu1ctl sensors preset 'aaaa*' cpu-temp --name cpu  # new entry for a UID pattern
vu1ctl sensors preset UID fan-speed --sensor nct6687-isa-0a20/fan3_input
vu1ctl sensors bind UID k10temp-pci-00c3/temp1_input --min 30 --max 90
vu1ctl sensors bind UID k10temp-pci-00c3/temp1_input  # range: first reading ± 10 %
vu1ctl sensors bind UID --file /run/load --min 0 --max 16  # file holding a number
vu1ctl sensors bind UID --filter .cpu.temp --command curl -s http://host/stats
vu1ctl sensors bind cpu --source 2 --file /run/load --min 0 --max 16  # the second source
vu1ctl sensors source add cpu --file /run/load --min 0 --max 16 --sink bar
vu1ctl sensors source add cpu --file /run/load --sink number --x 80 --y 110 --suffix %
vu1ctl sensors source sink cpu 2 --sink arc-above --gap 0
vu1ctl sensors source remove cpu 2
vu1ctl sensors name dial_000102030405060708090a0b cpu  # rename an entry
vu1ctl sensors backlight UID --rule 60=green --rule 85=orange --rule 100=red
vu1ctl sensors face UID           # stock face picked from the sensor
vu1ctl sensors face UID --title "NVME"  # blank face with own text
vu1ctl sensors backlight -g --fixed 0,255,0  # every configured dial
vu1ctl sensors backlight -g --inherit  # every configured dial takes default_backlight
vu1ctl sensors face UID --danger-zone  # keep the stock end-of-scale wedge
vu1ctl sensors layout --title-top 30 --arc-diameter 300  # every face
vu1ctl sensors layout UID --unit-size 12x18              # this dial only
vu1ctl sensors auto-range UID --window 30m --settle 5s
vu1ctl sensors auto-range UID --start-around 10  # start at current ± 10
vu1ctl sensors auto-range UID --aim 80           # after a zoom, reading near the end
vu1ctl sensors settings UID --poll-interval 2m  # read at most every 2 min
vu1ctl sensors settings cpu --source 2 --delta 5% --redraw-interval 10s
vu1ctl sensors settings cpu --delta inherit     # inherit it again
vu1ctl sensors preview UID --output face.png  # inspect it offline
vu1ctl sensors show                # dry run: readings, percents and colours
vu1ctl sensors run                 # through the daemon at localhost:5340
vu1ctl -a sensors run              # direct serial; the daemon must not run
vu1ctl -a sensors run -n           # skip provisioning: only dials the hub lists
vu1ctl sensors run --once          # one tick, waits for delivery
vu1ctl run                        # short for `sensors run`, same options
```

In direct mode `sensors run` provisions while a configured dial is missing,
which brings back dials that lost their bus address, and first logs how to skip
it. `provision = false` in the configuration or `-n`/`--no-provision` skips it:
only the dials the hub already lists are used. `--with-provision` always
provisions at startup, even with `provision = false`, and leaves out that hint.
Through a daemon all of these are ignored: the daemon provisions at its startup.
Ctrl+C stops a provisioning as soon as the hub answers the command it is
running; no further rounds are sent, and no transaction is cut short.

The configuration lives in `vu1.toml` in the user config dir, else the machine
one (see [Run](#run)), or `--config PATH`; `examples/vu1.toml` documents every
key. `init`, `bind`, `unbind`, `source`, `settings`, `name`, `preset`,
`backlight`, `face`, `layout`, `auto-range` and `-p`/`--forget` rewrite the file without its
comments. Each rewrite first copies the file it replaces to `vu1.toml.bak` (mode
0600, replacing an older backup); a rewrite that would change nothing writes
neither file, and a new file gets no backup. A running `sensors run` watches the
file and applies every change within a tick: each dial gets only what now
differs from what it last received (a new face only when its template, text,
layout or range changes), automatic ranges carry on for dials whose input, range
and auto-range settings are unchanged, and an invalid edit keeps the previous
version active.

**Defaults.** `default_backlight = { red, green, blue }` colours every dial
whose entry has no `backlight` key, preset dials included, and `default_value`
(0–100) is the needle of every dial with neither a needle source nor a `value`
of its own. `backlight = "none"` keeps a dial's backlight alone, and a dial's
own `value` or needle source wins over `default_value`; `value` cannot be
combined with a needle source, and commands that give a dial one remove it.
`bind` creates entries that inherit, and `sensors backlight --inherit` makes
existing ones do so. `show` reports the defaults, and an inheriting dial's
backlight mode as `inherit`.

Online dials without a `[[dial]]` entry go dark (needle 0 %, backlight off) by
default. `unconfigured = "defaults"` gives them `default_value` and
`default_backlight` instead, and `unconfigured = "leave"` never touches them.

**Entries and sources.** Each `[[dial]]` entry has a `name` and a dial: its own
`uid` (see below), or the one the `[uids]` table gives its name (`[uids]`
`gas = "55006b…"`). Both may be given if they agree; no UID or pattern may
stand for two names, in `[uids]` and entries together. A name in `[uids]`
needs no entry: `bind NAME`, `source add NAME` and `preset NAME` create one, a
dial without an entry is logged by that name, and rewrites leave out an
entry's `uid` that `[uids]` gives. Each entry reads zero or more
`[[dial.source]]` tables, in file order. Each
source has its own input (`sensor`, `command`, `file`, or a preset's), range
(`min` and `max`, or ±10 % of its first reading), auto-range and `sink`, which
says where its reading shows: the needle (the default), a bar along the scale
(`{ kind = "bar", thickness = 8 }`), an arc below or above it
(`{ kind = "arc_below" }`, `{ kind = "arc_above" }`, with `thickness` 4 and
`gap` 3 by default, and an optional `label` drawn along the arc in 5x7
capitals from its 0 % end, on its side away from the scale) or a number
(`{ kind = "number", x = …, y = … }`, with
`size` 10x14, `decimals` 0 and no `suffix` by default). The needle follows the
last needle source with a reading, on that source's range, which also labels the
face and drives the backlight rules; bars, arcs and numbers are drawn over the
face in file order. `sensors source add|remove|sink` edit a dial's sources,
`bind --source N` and `preset --source N` set the Nth (one past the last adds
one). Commands name a configured dial by its `name`, its UID or its UID
pattern; `bind`, `source add` and `preset` create an entry for a UID or pattern
that has none, named `--name`, else as `[uids]` names it, else (for a UID)
`dial_UID`. `sensors name` renames an entry along with its name in `[uids]`.

A dial's own input keys (`preset`, `sensor`, `command`, `file`, `filter`,
`interface`, `sum_interfaces`, `min`, `max`, `auto_range`) make a source as
well: source 1, which drives the needle with the dial's settings, before the
`[[dial.source]]` tables (which then count from 2). A dial with one needle
source thus needs no table, and rewrites write a first source that drives the
needle with no settings of its own this way.

**Settings.** `debug`, `poll_interval_ms`, `timeout_ms`,
`redraw_interval_ms` and `delta` set on a dial apply to all its sources; set on
a source, they override the dial's for that source. `redraw_interval_ms` (0 to
24 h, default 5000) is the least time between two redraws a bar, arc or number
causes: a changed reading waits, then shows once the interval has passed.
`delta` is the least change of a reading its sink takes, smaller changes being
ignored: a number in the reading's unit (`delta = 2`) or a percentage of the
source's range (`delta = "5%"`). `sensors settings DIAL [--source N]` sets
them, `inherit` unsets one.

**Presets.** `preset = "NAME"` in a source (or
`vu1ctl sensors preset DIAL NAME`) gives the source an input, a range and an
auto-range start margin; `cpu-temp`, `cpu-load`, `net-in` and `net-out` also
turn auto-range on, and `cpu-load` sets its ceiling. `sensors preset` also gives
the dial the preset's face, keeping the source's sink and settings and the
face's own layout values. Presets set no backlight, so their dials take
`default_backlight` unless they set `backlight`. Every other key of the source
overrides one of them: `sensor`, `command`, `file` or `interface` the input,
`min` and `max` each bound on its own, each `auto_range` value on its own
(`auto_range = "none"` to turn the preset's off), and
`auto_range.start_around` and `auto_range.ceiling` the margin and ceiling.
Rewrites keep `preset` and write only what differs from it, so the commands
above act as overrides; `bind` without `--min`/`--max` keeps a preset source's
range.

**Init.** `sensors init PRESET,PRESET,…` sets up several dials at once: it lists
the online dials through `-t`/`-a` (as `dial list` does) and gives the first
item to the first of them, the second to the next and so on: dials with a
`[[dial]]` entry in the order of their entries, then the others in bus order,
the order the hub numbers the dials along its bus. Items are comma- or
space-separated: a preset name; `PRESET=SENSOR` to read that sensor (needed by
`fan-speed` and `temperature`, and by any preset that finds several);
`net-in=IFACE` or `net-out=IFACE` for an interface or a pattern of them (see
below); `-` to leave that dial as it is. Each dial gets what `sensors preset`
gives its first source, and dials past the list keep their entries. New entries
are named after their preset (`cpu_temp`, then `cpu_temp_2`, …). Every item is checked on
this machine first: a preset that finds no input or several, an unknown sensor,
or more items than online dials saves nothing, and the error names each failing
dial. The result lists each dial with its order and the input it now reads. A
running `sensors run` picks the file up within a tick; otherwise start it.

**Order.** The order of the `[[dial]]` entries in `vu1.toml` is the order of the
dials. A dial's UID never changes, also across power cycles, so each entry keeps
its dial wherever it stands. Rewrites keep the entries where they are and append
new ones, so the first `init` writes the dials it sets up in bus order. To match
the order to where the dials stand, find each dial with
`vu1ctl dial identify UID red`, then move its `[[dial]]` block. `sensors show`
lists the entries in file order. `vu1ctl dial list` reads
`--sensors-config PATH` (default: `vu1.toml` as [Run](#run) finds it), lists the
dials with an entry in file order, each with its place there as `order`, and
puts the others last, by bus index.

**Names and patterns.** A `[[dial]]` entry's `name` is a lowercase letter or
`_`, then lowercase letters, digits and `_`, at most 32 characters, and unique
in the file; logs and `sensors show` use it. Its `uid` is a dial's UID or a
pattern in which `*` stands for any run of hex digits (`"0042*"`):

```toml
[[dial]]
name = "cpu"
uid = "000102030405060708090a0b"   # a UID

[[dial]]
name = "spare"
uid = "0c0d*"                       # or a pattern
```

`vu1ctl sensors name DIAL NEW_NAME` renames an entry. Each time `sensors run`
sees the online dials, an entry naming a UID drives that dial, and an entry
with a pattern drives the one online dial it matches that no entry names by
UID. A pattern matching several of them, or a dial two patterns match, is an
error: `run --once` fails, and `run` reports it and leaves those dials alone
(not even as unconfigured) until the dials or the file change. Two entries with
the same name, or naming the same UID or pattern, are a configuration error.

`vu1ctl hub compare` finds UIDs that do not match: it rescans the bus like
`hub scan` and lists the `name` and `uid` of every `[[dial]]` entry in the same `vu1.toml`
(file order), the dials found (bus index), the entries no dial on the bus
matches, the dials on the bus no entry drives, and the patterns that match
several. A missing `vu1.toml` is an error. Without a user `vu1.toml` it compares
with `/etc/vu1/vu1.toml`, the file of the service installed on Linux.

Preset faces are blank with drawn title and unit text. `--icons` on `init` or
`preset` uses the stock face with its icon instead, for the presets that have
one (`cpu-temp`, `cpu-load`, `gpu-temp`, `pump-speed` and `fan-speed`, the last
two on the fan face); the file then records
`face = { template = …, title = "", unit = "" }`.
`sensors face UID --template …` switches a single dial either way.

| Preset | Finds | Range | Face | Auto-range start |
| --- | --- | --- | --- | --- |
| `cpu-temp` | k10temp `Tdie`, else `Tctl`; zenpower likewise; coretemp `Package id`; `cpu_thermal`; `soc_thermal` | 30–90 °C, auto-range on, at least 30 wide | CPU TEMP, DEGREES C | ± 5 |
| `cpu-load` | the CPU time counters of the OS: all logical CPUs together | 0–40 %, auto-range on, at least 0–20 | CPU LOAD, PERCENT | ± 4 |
| `gpu-temp` | amdgpu `edge` of a card with a `junction` sensor; nouveau; `nvidia-smi` on PATH (first GPU); radeon; amdgpu `edge` (APU); xe `pkg` | 30–90 °C | GPU TEMP, DEGREES C | ± 5 |
| `coolant-temp` | a temperature labelled coolant, liquid or water | 24–48 °C | COOLANT, DEGREES C | ± 5 |
| `coolant-flow` | a fan-type reading labelled flow (aquacomputer drivers report dL/h) | 0–2400 | FLOW, DL/H | ± 200 |
| `pump-speed` | a fan-type reading labelled pump | 0–4800 RPM | PUMP SPEED, RPM | ± 400 |
| `fan-speed` | nothing: needs `sensor` | 0–2000 RPM | FAN SPEED, RPM | ± 400 |
| `drive-temp` | NVMe `Composite`; drivetemp | 20–80 °C | DRIVE TEMP, DEGREES C | ± 5 |
| `temperature` | nothing: needs `sensor` | 20–80 °C | no title, DEGREES C | ± 5 |
| `net-in`, `net-out` | the interface of the IPv4 default route (lowest metric) | 0–2 Mbit/s, auto-range on, at least 0–2 | NET IN / NET OUT, MBIT/S | ± 0.5 |

The search steps run in the order listed and the first one that matches anything
decides: one match is the input, several (two sockets, two drives, two loops)
are an error naming them, so set `sensor` to one. Of several fan-type matches,
the only one turning wins, since an unconnected header reads 0 RPM. The input is
looked up when a dial is first read (`run`, `show`, `preview`), kept until the
configuration reloads, and looked up again every 30 s while it is not found;
until then the dial shows ERROR with the reason. `sensors presets` runs every
search, and `show` and `run --once` report the input found as e.g.
`sensor k10temp-pci-00c3/temp1_input (preset cpu-temp)`.

`net-in` and `net-out` read `rx_bytes` and `tx_bytes` under
`<sysfs_root>/class/net/IFACE/statistics` and show the rate since the previous
tick in Mbit/s (10^6 bit/s). The first read of a counter waits 250 ms for a
second one, so a single `show` or `run --once` already has a rate; a counter
that restarts (driver reload) stalls the dial for one tick. The default route
comes from `/proc/net/route`, so IPv6-only hosts set `interface`. In
`interface`, `*` stands for any run of characters (`"enp*"`, `"Ethernet*"`): the
interfaces it matches are added up, an interface that appears counting from its
second read. `sum_interfaces = false` (`--sum-interfaces false` on `preset`)
makes more than one match an error naming them instead; a pattern that matches
nothing is an error too. On Windows, the filter interfaces stacked on an adapter
(`Ethernet-WFP Native MAC Layer LightWeight Filter-0000`) are left out, since
they repeat its counts.

`cpu-load` shows the share of CPU time spent busy since the previous tick, over
all logical CPUs together, so 100 % means every one of them busy whatever their
number (`sensors presets` reports the count found). Busy is everything but idle
and I/O wait: on Linux the `cpu` line of `/proc/stat`, on macOS the Mach host's
`HOST_CPU_LOAD_INFO` ticks, on Windows `GetSystemTimes`. Like the network rates,
the first read waits 250 ms for a second one (one wait covers both), and
counters that go back stall the dial for one tick. Light loads barely move a
0–100 % needle, so the preset zooms: auto-range with a 1 min window, a 3 s
settle time, a `min_zoom` of 20 and a ceiling of 100, so an idle machine shows
about 0–20 %, a burst widens the range within 3 s, a quiet minute zooms back in,
and full load sits at the top of the dial. `cpu-temp`, `net-in` and `net-out`
zoom the same way, `cpu-temp` to no less than 30 °C across and the network rates
to no less than 0–2 Mbit/s, so an idle link shows 0–2. `auto-range UID` changes
single values (the others stay the preset's), `auto-range UID --off` turns it
off.

`-g`/`--global` in place of a dial applies a command to every dial in
`vu1.toml`; `auto-range` takes those with the source it sets, `settings` those
with a source, and `preview` those with a face or a bar, arc or number source,
writing `FILE-NAME.png` per dial. If any dial fails, nothing is saved and the
error names it. `layout -g` sets the default every face inherits, as `layout`
without a dial does.

Each tick reads every bound input once (the sensors in one sample), scales each
reading to 0–100 % (min above max inverts the scale; out-of-range readings pin
the needle) and sends only changed needle and backlight values. A rule applies
up to its percentage, the first matching rule wins, then `--fallback`. Through
the daemon, the dial list is refreshed every 10 s and a lost connection is
retried with backoff up to 30 s, after which everything is resent. In direct
mode the port is held for the whole run. Stopping leaves the dials at their last
values.

**Poll interval.** `settings DIAL --poll-interval 2m` (`poll_interval_ms =
120000` in `vu1.toml`, 1 s to 24 h) reads the dial's inputs at most once per
interval instead of every tick, for inputs that are slow or costly to read or
change slowly; `--poll-interval inherit` removes it. In between, a source keeps
its last reading, a failed read included. Other sources reading the same input
still read it every tick. A network or CPU rate that only such sources read is
measured over the 250 ms first-read wait, not averaged over the interval.
Changing a source's input or interval reads it at the next tick.

**Commands and files.** Instead of a sensor, `bind` takes
`--command PROGRAM [ARG]...` (it takes every argument after it, so give it last;
`command = [...]` in `vu1.toml`) or `--file PATH` (`file = "..."`). Each tick
the command runs without a shell, killed after `sensors_timeout_ms` (at most one
tick) or the `timeout_ms` of the source or its dial (100 ms to 60 s, not
shortened to the tick; also for `gpu-temp` when it finds `nvidia-smi`), or the file is read whole;
either is capped at 1 MiB. A command slower than the tick delays every dial, and
the ticks it overran are skipped, so pair a long `timeout_ms` with
`poll_interval_ms`. Sources sharing one command run it with the longest of their
timeouts. Its output, surrounding whitespace aside, must be a number Rust parses
as `f64` (`42`, `-1.5`, `1e3`). With `--filter` (`filter = "..."`) the output is
JSON instead and the jq filter (run by [jaq](https://github.com/01mf02/jaq))
reduces it to a number: its first output counts, and `.` takes a bare JSON
number. Filters need the `source_json` Cargo feature, on by default; a build
without it rejects them. Commands and files have no label or quantity, so a face
whose needle reads one shows only the `--title` and `--unit` given. Several
sources sharing one command or file read it once per tick.

**ERROR.** A source without a usable reading (a sensor missing or unreadable, a
command failing, timing out or printing no number, a file missing, a filter
giving no number, or a first reading that gives no ±10 % range) keeps showing
its last usable reading, and `run` reports it as `dial NAME source N`. A dial
none of whose sources has a usable reading shows ERROR in 20×28 white letters
(the 10×14 lettering doubled) on a black box and its needle stays where it
was; its backlight keeps its last colour unless it is fixed or inherits a
default. A generated face drops its numbers for the box and comes back labelled
once readings resume. A dial without a generated face gets a blank display with
the box, which stays after the input recovers: vu1ctl has no image of the dial's
own to put back. `run --once` fails when any dial stalls, after delivering ERROR.

A source without `min`/`max` (in `vu1.toml` or `bind`) takes its range from
its input: `sensors run` sets it to the first reading ± 10 % of that reading,
widened to whole numbers whose span is a multiple of 4 so the numbers on the 25
%, 50 % and 75 % ticks are whole (60 °C gives 54–66 labelled 57, 60, 63; 42.6 °C
gives 37–49 labelled 40, 43, 46). It is kept across configuration reloads while
the input stays the same; a restart sets it again. A first reading of exactly 0
gives no range, so the dial shows ERROR until a non-zero reading arrives. `show`
and `preview` use the current reading the same way.

**Generated face.** With `face`, the dial's background keeps the icon and title
of a stock face from `app/image_pack` (embedded in `vu1ctl`), moved up a few
pixels, and draws the rest. The unit sits inside the arc in a 6×9 lettering, a
size up from the stock 5×7. The scale is redrawn like a clock face: 2 px bold
ticks every 25 % (0 % to 100 %) and 1 px minor ticks every 5 % between them,
about half as long, all standing on the same inner edge and pointing outward.
The arc is wider than the stock one (inner radius 145 px around the needle's
pivot instead of 137 px) while every tick stays on the needle's line, so the
display edges cut the 0 % and 100 % ticks short. The active range's numbers sit
on the 25 %, 50 % and 75 % bold ticks in the stock 5×7 digits, each centred on
its tick's line just outside the arc; the 0 % and 100 % ticks, which run off the
display, carry none. The stock danger zone wedge (about 82–100 %) is left out
unless `--danger-zone` (`danger_zone = true` in the dial's `face`) keeps it.
`--template` picks `cpu-temp`, `cpu-load`, `gpu-temp`, `gpu-load`, `fan-speed`
or `blank`; by default `cpu-temp` is used for k10temp, coretemp and zenpower
temperatures, `gpu-temp` for amdgpu, radeon, nouveau, i915 and xe temperatures,
`fan-speed` for fans, and `blank` otherwise. `--title` and `--unit` replace a
stock face's own text and are drawn in capitals; on `blank` they default to the
sensor's label (at the stock title size, or at label size when it would not fit)
and its quantity in the stock wording, such as `DEGREES C`, and for commands and
files to nothing. The face is redrawn and sent only when the range changes;
identical faces are byte-identical, so the daemon skips resending them. Through
the daemon the face is also stored as the dial's image and restored on daemon
restart.

**Face layout.** `layout` sets where faces draw their parts and how large.
Without a UID it sets the default every face inherits (`[face_layout]` in
`vu1.toml`); with one, values of that dial's own (its `[dial.face.layout]`),
which win over the default value by value. Only the given values change;
`--reset` forgets the values set at that level so they are inherited again, and
`face` keeps a dial's own values when it changes the template. Tops count pixel
rows from the top of the 144-row display; sizes are `5x7` and `6x9` lettering,
or `10x14` and `12x18` at two pixels per dot. The built-in defaults:

| Option | Built-in default |
| --- | --- |
| `--title-top` | `auto`: 35 below a stock face's icon, 15 on `blank` |
| `--title-size` | `auto`: the stock title artwork; on `blank`, `10x14`, or `5x7` when too wide |
| `--unit-top`, `--unit-size` | 100, `6x9` |
| `--middle-number-top` | `auto`: just outside the arc, over the 50 % tick |
| `--quarter-numbers-top` | `auto`: just outside the arc, on the 25 % and 75 % ticks |
| `--number-size` | `5x7` |
| `--arc-diameter` | 290 (200–450) |
| `--major-tick-length`, `--minor-tick-length` | 15, 8 (1–60) |

The arc diameter is that of the ticks' inner edge around the needle's pivot
below the display; every tick stays on the needle's line at any size, and the
display edges cut the 0 % and 100 % ticks short past about 310. A layout whose
text would run off the display, or whose numbers outside the arc would leave it,
is rejected; a default that would no longer fit some dial's face is rejected for
all. Both tables are written only when they set something.

Every layout value is given outright or relative to the value it inherits (the
built-in one for the default, the default for a dial):

| Form | Meaning | Example on 35 |
| --- | --- | --- |
| `N` | this value | `30` → 30 |
| `N+`, `N-` | add or subtract N | `5-` → 30 |
| `%N` | N % more | `%10` → 39 (rounded) |
| `%N-` | N % less | `%10-` → 32 (rounded) |

Sizes step through `5x7`, `6x9`, `10x14`, `12x18` with `N+`/`N-`, and with
`%N`/`%N-` take the size nearest the scaled glyph height (ties to the larger);
an automatic title size steps from `10x14`. An offset on an automatic number
position moves the automatic place, which still follows the arc. A dial's offset
counts from the default even if the dial set another value before. In `vu1.toml`
offsets are strings, e.g. `title_top = "5-"`.

**Automatic range.** With `auto-range`, the dial's range (`--min`/`--max`, or
the first reading ± 10 % without them) is only the starting range. Every
`--window` (default 30 minutes) the range is refit to the readings seen since it
last changed, and placed so the needle shows the current reading at the aim:
`--aim` percent of the dial (`aim` in the file), else `default_auto_range_aim`,
else 50, the middle. The refit is the narrowest range that covers those
readings, is at least `--min-zoom` wide and puts the current reading at the aim;
it is then rounded outward to a whole step of 1, 2 or 5 × 10ⁿ and grown to a
span that is a multiple of 4, on the side that keeps the needle nearest the aim,
so the numbers on the 25 %, 50 % and 75 % ticks are whole: readings of 30–50 °C
ending at 40 give 30–50. A range narrower than 4 is rounded the same way in
hundredths, and its numbers carry up to two decimals: readings of 0.6–1.4 Mbit/s
ending at 1 give 0.6–1.4, labelled 0.8, 1 and 1.2. `--min-zoom` is how far the
dial zooms in at most, and no range is narrower than 0.04.

A range never crosses zero when the readings stay on one side of it, so rates
and speeds do not get negative scales, nor passes a `--ceiling` (`ceiling` in
the file, 100 for `cpu-load`) while the readings stay at or below it, so a
percentage tops out at 100. Against either bound the aim gives way and the range
stops there: a net dial idling at 0.1 Mbit/s with `--min-zoom 1` refits to 0–1,
the needle resting near the beginning whatever the aim, a CPU idling at 5 %
after a burst to 100 % in the window refits to 0–100 (not to a range past 100
that centres 5), and full load refits to e.g. 88–100 with the needle at the end.
A reading that stays outside the range for `--settle` (default 5 s) refits at
once the same way and restarts the window; shorter spikes only pin the needle.
The needle, backlight rule percentages and the generated face all follow the
active range. The range lives in memory: a restart begins again from the
configured one.

With `--start-around N`, or for a preset dial without it the preset's margin
from the table above, the configured range is used only until the first reading
arrives; the range then starts 2 × N wide (at least `--min-zoom`), placed at the
aim and rounded like a refit (42.6 with N = 10 gives 31–55), and the first
window starts there. It also re-anchors when `sensors run` restarts or reloads
its configuration.

`deploy/vu1-sensors.service` runs `vu1ctl sensors run` as a user service after
`vu1.service`.

## Demo

```sh
vu1ctl demo                        # through the daemon, until Ctrl-C
vu1ctl -a demo --duration 5m       # direct serial for five minutes
```

Every online dial pretends to be a random gauge — CPU or GPU temperature and
load, fan speed, or a blank face such as `NVME TEMP`, `POWER` or `VCORE` — and
acts out scenes of 20–45 s, each with a freshly generated face, a needle that
drifts with spikes, sweeps or steps between levels, and a backlight that follows
traffic-light colours, a blue-to-red heat scale, a rainbow or one colour. Some
drifting scenes zoom their range half-way, relabelling the face the way
`auto-range` does. Dials that come online later join in. The demo needs no
sensor configuration, only sends what changed, and leaves the dials showing its
last scene; a following `sensors run` resends everything it owns.

## Service and hardware permissions

### Linux and macOS system services

```sh
vu1ctl install                                  # the single attached hub
vu1ctl install --serial-port /dev/serial/by-id/usb-FTDI_…   # name the hub
vu1ctl service enable                           # start at boot
vu1ctl service start
vu1ctl uninstall
```

`install` writes one service definition, built from text inside the executable,
and a `vu1.toml` when there is none, then prints what it wrote. A `vu1.toml` it
keeps must load on this OS (no other OS's `source`, for one), or `install` fails
before writing anything. The service runs `vu1ctl sensors --config … run`
directly on the hub's serial port: no daemon, and the service manager restarts
it 5 s after a failed run. `install` does not copy the executable and never runs
`systemctl` or `launchctl`: putting `vu1ctl` where the service manager looks is
yours, and [`vu1ctl service`](#managing-the-installed-service) starts and
enables it.

| | Linux (systemd) | macOS (launchd) |
| --- | --- | --- |
| Definition | `/etc/systemd/system/vu1.service` | `/Library/LaunchDaemons/com.vu1.plist` (`Disabled`) |
| Configuration | `/etc/vu1/vu1.toml` | `/Library/Application Support/vu1/vu1.toml` |
| Executable | `vu1ctl` on systemd's search path (`/usr/local/bin`, `/usr/bin`, …) | `vu1ctl` in `/usr/local/bin`, `/opt/homebrew/bin`, `/usr/bin`, … |
| Account | transient (`DynamicUser=`), in the serial port's group | `nobody` |
| Logs | the journal | `/Library/Logs/vu1.log` |

```sh
# Linux
install -m755 vu1ctl /usr/local/bin/vu1ctl
vu1ctl service logs -f
```

Without `--serial-port` the service passes `--auto-serial` and finds the single
attached hub at every start; with it, `--target PORT`. On Linux `install` needs
the port (the attached hub's, without `--serial-port`) to find the group that
may open it, which the service joins (`uucp` or `dialout` on most
distributions); a port without such a group is an error.

**Only root configures the service.** It reads its configuration only from the
file above, named by `--config`, never from a user's XDG directories or
environment. `install` makes that file and its directory root-owned (0644,
0755), also when they existed. Bind dials with
`vu1ctl sensors --config /etc/vu1/vu1.toml preset …` (or `bind`, `-p` with
`--sensors-config`); a rewrite keeps the file's owner and mode, and the running
service applies it within a tick. A file that a rewrite creates is private
(0600, in a 0700 directory), so run `install` before the first `init`. See the
security notes in [README.md](README.md#security-model).

On Linux the service runs without capabilities, for itself and anything it
starts (an empty `CapabilityBoundingSet=`, `NoNewPrivileges=`), with a read-only
system, no home directories, a private `/tmp` and protected kernel tunables,
modules, logs and control groups. It keeps device access (without
`ProtectClock=`, which would close it) for commands such as `nvidia-smi`.
`uninstall` deletes only the definition; `vu1ctl service stop` and
`vu1ctl service disable` first.

### Managing the installed service

`vu1ctl service` drives the service manager on the service `install` set up.
Changing the service needs root, or on Windows a terminal opened with "Run as
administrator"; `status` and `logs` do not. Each command but `logs` prints the
service's state, whether it starts with the system and its command line
(`--json`: `services` with `state`, `enabled` and `command`).

| `vu1ctl service …` | Linux (systemd) | macOS (launchd) | Windows (SCM) |
| --- | --- | --- | --- |
| `status` | `systemctl show` | `launchctl print`, `print-disabled` | queries `vu1` |
| `start` | `systemctl start` | `launchctl bootstrap` (`kickstart` when loaded) | starts and reports an early stop |
| `stop` | `systemctl stop` | `launchctl bootout` | stops |
| `restart` | `systemctl restart` | `bootout`, then `bootstrap` | stop, then start |
| `enable` | `systemctl enable` | `launchctl enable` | automatic (delayed) start |
| `disable` | `systemctl disable` | `launchctl disable` | manual start |
| `edit -- ARGS…` | rewrites `ExecStart=`, `daemon-reload` | rewrites the plist | changes the command line |
| `logs [-f] [-n N]` | `journalctl --unit vu1.service` | `/Library/Logs/vu1.log` | the `--log-file` of its command line |

On Linux `start`, `restart` and `enable` first run `systemctl daemon-reload`
when the unit changed on disk, so they also apply a fresh `install`.

`service logs` prints the service's log as text (not with `--json`): every
line, or the last `-n N`, and with `-f` the last 10 (unless `-n` says
otherwise), then what the service logs next, until Ctrl+C. A log file is read
together with the `PATH.1` that a log over 10 MiB is renamed to, and following
it continues in the new file after that rename. The logs stay after
`uninstall`; on Windows `logs` needs the installed service to find its file. On
Linux reading a system service's journal may need membership in the
`systemd-journal` or `adm` group (or root).

`service edit -- ARGS…` replaces every argument after `vu1ctl` and keeps the
rest of the definition:

```sh
vu1ctl service edit -- --target /dev/ttyUSB0 \
    sensors --config /etc/vu1/vu1.toml run
```

The arguments must parse as a vu1ctl command line, and on Windows keep
`--service vu1`, which the SCM needs; anything else is refused before the
service is touched. A running service keeps its old arguments until
`service restart`. Running `vu1ctl install` again resets the definition to the
default, keeping `vu1.toml`.

### Per-user services

`deploy/vu1-user.service` runs the daemon from the user's own config/state
paths, which that user can change. Copy it to
`~/.config/systemd/user/vu1.service`, then use `systemctl --user daemon-reload`
and `systemctl --user enable --now vu1.service`. Inspect stderr through the
journal. Set paths matching any XDG overrides before enabling. The user needs
access to the hub's serial device.

The hidden global `--service NAME` runs `daemon` or `sensors run` under a
service manager: on Windows it registers with the SCM, on Linux and macOS it
changes nothing. The global `--log-file PATH` writes logs there in the stderr
format; a log over 10 MiB is renamed to `PATH.1` at startup.

`deploy/macos/` holds `com.vu1.daemon.plist` and `com.vu1.sensors.plist`
(LaunchAgents, the user units' counterparts). launchd does not expand `~`, so
install them with `@HOME@` replaced:

```sh
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs/vu1"
for f in com.vu1.daemon com.vu1.sensors; do
  sed "s#@HOME@#$HOME#g" "vu1/deploy/macos/$f.plist" \
    > "$HOME/Library/LaunchAgents/$f.plist"
  launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/$f.plist"
done
launchctl print "gui/$(id -u)/com.vu1.daemon"   # status
tail -f "$HOME/Library/Logs/vu1/daemon.log"
launchctl bootout "gui/$(id -u)/com.vu1.daemon"  # stop and unload
```

A failed run restarts after 5 s; a clean exit does not. launchd sends SIGTERM
and waits `ExitTimeOut` (20 s daemon, 10 s sensors). launchd has no ordering:
`sensors run` retries the daemon until it answers.

### Windows (SCM)

From a terminal opened with "Run as administrator":

```powershell
.\vu1ctl-windows-x86_64.exe install   # or: vu1ctl install
vu1ctl install --with-pawnio           # also install PawnIO, for CPU sensors
vu1ctl install --with-pawnio --pawnio-version 2.3.0 --pawnio-sha 9f…
vu1ctl service status
vu1ctl service logs -f
vu1ctl uninstall                       # stop and delete the service
```

`install` does everything at once and can be re-run to update an installation
(it stops the service, replaces the executable and reapplies the settings):

- copies the running executable to `$env:ProgramFiles\vu1\vu1ctl.exe` and adds
  that directory to the machine `Path` (open a new terminal to use it);
- creates an empty `vu1.toml` when it is missing; one it keeps must load on
  Windows, or `install` fails before changing anything;
- with `--with-pawnio` (x86-64), installs PawnIO 2.2.0 unless some PawnIO is
  installed: downloads its official setup from
  <https://github.com/namazso/PawnIO.Setup/releases> in process over HTTPS,
  checks its pinned SHA-256, runs it silently and deletes it; a failed download
  or setup stops `install` before the service is registered. Whenever PawnIO is
  installed, `install` also downloads the CPU's PawnIO module, so the service
  needs no network to start; `uninstall` deletes it and leaves PawnIO. When a
  SHA-256 differs from the pinned one (an upstream rebuild, say), `install`
  stops and says so; `--insecure` uses the download anyway, with a warning, and
  the service keeps using that module;
- `--pawnio-version TAG` picks another PawnIO.Setup release for `--with-pawnio`,
  and `--pawnio-modules-version TAG` another PawnIO.Modules release for the
  module (the tag's `release_<TAG with _ for .>.zip`). Each needs its SHA-256,
  `--pawnio-sha` of `PawnIO_setup.exe` and `--pawnio-modules-sha` of this CPU's
  `IntelMSR.bin` or `AMDFamily17.bin`, unless `--insecure` takes the download
  unchecked;
- registers and starts the SCM service `vu1`, which runs
  `vu1ctl sensors --config … run` directly on the hub's serial port, no daemon:
  `--auto-serial` finds the single attached hub at every start,
  `--serial-port COM3` names one instead; it reports a service that stops right
  after starting, with its log.

Windows has no per-user services for third-party programs, so both scopes are
SCM services. `--scope user` (default) keeps the installing user's
`%APPDATA%\vu1\vu1.toml` and logs in `%LOCALAPPDATA%\vu1\logs`, so CLI defaults
and `-p` act on the file the service reads; elevate as the user whose files
these are. `--scope machine` uses `%ProgramData%\vu1\{vu1.toml,logs}`.
`uninstall` keeps configuration and logs, and removes the installed executable
unless it is the one running. It leaves PawnIO, which other programs may use;
remove it under Settings > Apps.

The service runs as its virtual account `NT SERVICE\vu1` with only
`SeChangeNotifyPrivilege`, Modify on its log directory and Read on its
`vu1.toml` (and on files later written in its place). When PawnIO is installed,
`install` registers it as LocalSystem instead, still holding only
`SeChangeNotifyPrivilege`, since only SYSTEM and administrators may open PawnIO;
re-run `install` after installing or removing PawnIO to switch. As LocalSystem
it also runs `--command` inputs as SYSTEM, so whatever can write its `vu1.toml`
(with `--scope user`, any program of that user) can run a command as SYSTEM; use
`--scope machine` or leave out PawnIO where that matters. It starts
delayed-automatically (`vu1ctl service disable` makes it manual); a failed run
restarts after 5 s, a clean stop does not. It holds the hub's port while it
runs, so other commands that reach the hub fail port-busy: `vu1ctl service stop`
first, `vu1ctl service start` after. It runs `--command` inputs without the
user's profile or `PATH` additions: use absolute paths. Its default source is
`windows`; with `lhm`, run LibreHardwareMonitor with its remote web server
enabled on port 8085 (its loopback server works from a service, as does
`nvidia-smi`). Scheduled tasks at logon were rejected: "End task" kills without
a stop event, a console task opens a window, and the minimum restart interval is
1 minute.

### Hardware permissions on macOS and Windows

macOS `/dev/cu.*` devices and Windows COM ports are open to every local user; no
udev-like group restriction exists, so `70-vu1.rules` has no counterpart. Daemon
ownership is still exclusive: direct clients fail port-busy while the daemon
owns the port. The FT231X (0403:6015) uses Apple's built-in FTDI driver and, on
Windows, FTDI's VCP driver from Windows Update; a D2XX-only install shows no COM
port.

## Serial diagnostics

`RUST_LOG=vu1ctl::serial=debug` makes `vu1ctl`, including `vu1ctl daemon`, print
every serial line sent and received, stale-input drains and reply deadlines on
stderr:

```sh
RUST_LOG=vu1ctl::serial=debug vu1ctl -a dial set UID 50
```

Percent and backlight writes wait `serial_reply_timeout_ms` (500 ms) for their
ACK; every other command waits `serial_command_reply_timeout_ms` (5 s). Direct
mode uses these defaults.

## Verification boundaries

Focused Rust transcript/controller/storage/network/CLI tests exercise host
contracts using isolated ports and a POSIX TTY emulator. They cannot prove real
firmware timing, RX capacity, display behavior or physical delivery. Hardware
acceptance must record firmware/hardware/protocol versions and outcomes for UID
discovery, needle/RGB, calibration/easing, presets, image transfer, software
reapplication, bus reset and shutdown. See `PROTOCOL.md` for evidence and
unavoidable same-command late-ACK/UDP limitations.

Per OS (Linux, macOS, Windows), with a real hub, record firmware/hardware
versions and outcomes for: `-a` discovery; direct and daemon modes; port-busy
between daemon and a direct client; provisioning; needle and RGB; image
transfer; easing; `hub reset`; shutdown zero/off on Ctrl+C and on service stop
(and on Windows reboot); replug while running; sleep/resume (macOS and Windows
re-enumerate the `cu`/COM device); `sensors presets` finding `cpu-temp` and
`net-out`, and `sensors run --once` delivering them; on Windows, killing the
daemon process makes the SCM restart it after 5 s.
