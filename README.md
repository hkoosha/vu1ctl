# vu1ctl

Controls VU1 dials: a CLI for dials, backlights and images, and sensor streaming
that drives the dials from hardware readings or commands.

```sh
vu1ctl install      # sensor streaming service: Linux, macOS and Windows
vu1ctl -a dial list # -a: the single attached hub; or -t PORT
```

```sh
# Example config, to show some sensors. This will initialize a config file and
# you might need to move that file to proper location based on your setup:
vu1ctl -a sensors init cpu-temp,gpu-temp,pump-speed,net-out,net-in,fan-speed=nct6687-isa-0a20/fan3_input
```

[OPERATIONS.md](OPERATIONS.md) covers building, configuration, services and
every command; [PROTOCOL.md](PROTOCOL.md) the hub's serial protocol.

## Is This Safe?

No. This is vibe-coded. I just wanted to get my VU1 dials working and it is in a
good-enough state for me. Use it at your own risk. At some point in the future,
I might review the code. But with my patience these days, that is extremely
unlikely.

I do not own a MacOS or Windows machine, so while the code is there, I cannot
test it. The Linux parts are working on my machine(R).

## Security model

**vu1ctl has no authentication, authorization or input validation beyond what
keeps the hardware working. This is deliberate: security is left to the system
it runs on, and so to you.**

- **Anyone who can open the hub's serial port controls every dial**, including
  calibration, provisioning, power and reset. On Linux that is root and the
  port's group (`uucp` or `dialout`, which the service joins); on macOS and
  Windows every local user. Keep the machine's users trusted.
- **Sensitive information is yours to keep out.** Images, sensor readings and
  command output go onto the dials, and `vu1.toml` is readable by every local
  user on Linux and macOS. Do not bind sources, or write commands, whose values,
  labels or secrets you would not show to every local user, or to anyone in
  front of the dials.
- **Serial ports are yours to keep apart.** vu1ctl writes to whatever port it is
  given; `--auto-serial` takes the single attached hub-like FT231X (USB
  0403:6015). Name the hub by a stable path such as `/dev/serial/by-id/…`, or
  its COM port on Windows (`vu1ctl install --serial-port`), when anything else
  could match.
- **Commands are a data source, and so a way in.** `vu1.toml` can run arbitrary
  commands and read arbitrary files, and their output is trusted as readings.
  Whoever can change that file, or the programs and scripts it names, runs code
  as the sensors service. Keep both writable only by root, and do not build
  commands from values you do not control.

What `vu1ctl install` does about it on Linux and macOS: the service runs
`sensors run` directly on the hub and reads its configuration only from a
root-owned file (`/etc/vu1/vu1.toml` on Linux,
`/Library/Application Support/vu1/vu1.toml` on macOS). On Linux it runs as a
transient unprivileged account without any capability, sandboxed. `install` only
writes files: reloading, enabling and starting the service are left to you. That
narrows who can configure the service; it adds no authentication anywhere.

On Windows, `vu1ctl install` (from a terminal opened with "Run as
administrator") copies the executable to `%ProgramFiles%\vu1`, adds that to the
machine `Path`, and registers and starts one service, `vu1`, which runs
`sensors run` directly on the hub. It runs as its virtual account
`NT SERVICE\vu1` (as LocalSystem once PawnIO is installed, which only SYSTEM may
open) holding only `SeChangeNotifyPrivilege`, with access to just its own files.
With the default `--scope user` the configuration lives in the installing user's
`%APPDATA%\vu1`, so that user can change what the service runs;
`--scope machine` puts it in `%ProgramData%\vu1`. `vu1ctl uninstall` removes the
service and the program and keeps configuration and logs.
