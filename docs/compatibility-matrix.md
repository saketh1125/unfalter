# Unfalter Compatibility Matrix (Read-Only Preview)

This matrix records what is implemented and verified across platforms, distinguishing **physical hardware evidence**, **hosted CI VM evidence**, and **deferred targets**.

## Platform Matrix

| Target | Machine Check | Local History (`SQLite WAL v3`) | Opt-In Scheduling | Manual CPU Calibration (`cpu.quick` v1) | Status |
| --- | --- | --- | --- | --- | --- |
| **Windows 11 (`x86_64-pc-windows-msvc`)** | Physical hardware verified (`GetDiskFreeSpaceExW` vs `DriveInfo`; `IOCTL_BATTERY_QUERY_INFORMATION` vs `powercfg`). | Physical hardware + integration tests verified (`%LOCALAPPDATA%\Unfalter`, `collect.lock`, WAL, v1→v2→v3 verified backups). 30-run collector overhead measured (`21.44 ms` median, `62.50 ms` p95 CPU, `9.43 MiB` max RSS). | Registration/removal and direct collector gating verified interactively; live 5-min firing over sleep/resume/logoff requires interactive session testing outside sandboxes. | Verified on physical Windows 11 (`i7-14650HX`, build `26200.9974`): cross-run median `100.14 ms`, scaled MAD `0.91%`. Thermal coverage explicitly reported `UNSUPPORTED` (`no_unprivileged_thermal_source`). | Supported (preview) |
| **Fedora (`x86_64-unknown-linux-gnu`)** | Physical Fedora 45 (`kernel 7.3.4-300.fc45`) verified (`statvfs` vs `df -B1 -P /` byte-exact; `BAT1` sysfs `energy_full` byte-exact; `DISK-001` & `BAT-001` raised accurately). | Physical Fedora 45 verified (`$XDG_STATE_HOME` / `~/.local/state/unfalter`, `0700` dir, WAL, contention, 30-run avg `~5 ms` wall, `~6 MiB` RSS, `60 KiB` DB). | Physical Fedora 45 verified (`schedule enable/disable/status`; system read-only drop-ins under `/usr/lib/`, `/run/systemd/`, `/etc/systemd/` ignored). Live timer firing over sleep/resume pending. | Physical Fedora 45 verified (`cpu.quick` median `~123 ms`, `linux.hwmon` `acpitz` temperature, `power_supply` AC/battery). | Supported (preview) |
| **Ubuntu (`x86_64-unknown-linux-gnu`)** | Hosted CI VM (`ubuntu-24.04`) passes `cargo test --locked --workspace`. Physical Ubuntu LTS hardware verification is **deferred**. | Hosted CI VM tests pass. Physical Ubuntu LTS verification is **deferred**. | Compiled/linted; native Ubuntu LTS `systemd` hardware check is **deferred**. | Hosted CI VM tests pass. Physical Ubuntu LTS thermal/battery calibration is **deferred**. | CI VM verified; physical hardware deferred |
| **macOS / ARM64** | Not supported (`UNSUPPORTED`, exit `4`). | Not supported. | Not supported. | Not supported. | Out of scope |

## Signal & Source Coverage

| Signal | Metric ID | Windows Source | Linux Source | Known Limitations |
| --- | --- | --- | --- | --- |
| System volume free ratio | `volume.available_ratio` | `windows.get_disk_free_space_ex` | `linux.statvfs` | Available space can reflect per-user quotas or reserved blocks. |
| Battery capacity ratio | `battery.full_charge_ratio` | `windows.battery_class` | `linux.power_supply` | Hardware/firmware estimate; desktop machines report `ABSENT`. |
| CPU quick benchmark | `cpu.quick` (`v1`, `fixed-mix-150m-v1`) | `Instant` + `GetSystemTimes` / `GetProcessTimes` + `PowerGetActiveScheme` | `Instant` + `/proc/stat` + `/proc/self/stat` + `platform_profile` | Single-threaded fixed workload; storage/memory/standard/deep tiers return `UNSUPPORTED_TIER` (exit `4`). |
| CPU starting temperature | Session context `temperature` | `windows.thermal` (`UNSUPPORTED` unprivileged) | `linux.hwmon` / `linux.thermal_zone` | Missing thermal coverage is never faked as `0 °C` and lowers `CPU-001` confidence. |
