# Unfalter

Unfalter is a local-first system longevity utility for Windows and Linux. Machine Check reads available space on the system volume and battery capacity where supported. It reports current conditions and coverage. `check` and `watch` run without administrator access and create no local history.

Download the `0.2.0` release for Windows or Linux x86-64 from [GitHub Releases](https://github.com/saketh1125/unfalter/releases) (see the [0.2.0 release notes](docs/releases/v0.2.0.md)). The [installation guide](docs/install-and-uninstall.md) covers verifying the download and running it offline.

Unfalter Desktop 0.3.8 is available for [Windows x64](https://github.com/saketh1125/unfalter/releases/tag/v0.3.8-windows) and [Linux x86-64](https://github.com/saketh1125/unfalter/releases/tag/v0.3.8-linux). The Windows release includes a notification-area panel. See the [Code signing policy](SECURITY.md#code-signing-policy) for installer provenance and publisher trust.

## Run Machine Check

With Rustup installed, Cargo uses the toolchain pinned in `rust-toolchain.toml`. Building also requires a native C compiler for bundled SQLite, using MSVC on Windows or a C toolchain on Linux.

```sh
cargo run --locked --bin unfalter -- check
cargo run --locked --bin unfalter -- check --json
cargo run --locked --bin unfalter -- check --html > report.html
```

The HTML report uses inline CSS and local evidence links. The shell redirection creates the file. The executable writes the report to stdout and diagnostics to stderr.

| Metric | Windows source | Linux source |
| --- | --- | --- |
| `volume.available_ratio` | Current user's available and total bytes on the Windows directory's volume via `GetDiskFreeSpaceExW` | Available blocks and total blocks on `/` via `statvfs` |
| `battery.full_charge_ratio` | Current full-charge and design capacity from a matched battery-class query | Matched energy or charge fields for one battery under `power_supply` |

Pilot rules flag 10% or less available volume space and a reported battery capacity below 80% of design. These are system conditions. Battery capacity is a hardware estimate and the volume values can reflect quotas. Native hardware coverage is tested separately from the synthetic fixtures and CI.

## Save and share local history

```sh
cargo run --locked --bin unfalter -- collect --tier light --json
cargo run --locked --bin unfalter -- export --json
cargo run --locked --bin unfalter -- report --output saved-report.html
```

`collect --tier light` saves one usable Machine Check snapshot. `export` and `report` use the latest saved snapshot and never start a new probe. Export includes `run_id` and `sampled_at_utc` alongside observations and findings. Reports are self-contained and require a new output filename. Deep collection is reserved for a later milestone.

Unfalter keeps history in `%LOCALAPPDATA%\Unfalter\history.sqlite3` on Windows and `$XDG_STATE_HOME/unfalter/history.sqlite3` on Linux, falling back to `$HOME/.local/state/unfalter` on Linux. The filesystem must support local SQLite WAL operation. Network volumes and unclassified Linux FUSE mounts are unsupported for history. A successful write prunes data older than 48 hours. History writes pause at the database budget or when a required checkpoint is blocked.

## Enable scheduled collection

From an executable path that will stay in place, run:

```sh
unfalter schedule status --json
unfalter schedule enable
unfalter schedule disable
```

`enable` registers a current-user job in Windows Task Scheduler or a user systemd timer on Linux. `disable` removes that registration. The job uses one-shot collection, a five-minute trigger, and a 15-second execution limit. It does not wake the computer. The collector checks for an eligible user session and skips if the latest saved sample is less than five minutes old on AC or 15 minutes old on battery or unknown power. An overlapping collection also skips. `schedule status --json` and `status --json` report persisted scheduled launch and skip telemetry when local history exists.

## Calibrate and evaluate CPU baselines

```sh
unfalter status --json
unfalter calibrate --json
unfalter benchmark --tier quick --json
```

`calibrate` runs five repeats of the versioned `cpu.quick` workload (`fixed-mix-150m-v1`) using a monotonic clock under unprivileged safety gates (cancellation, 30-second repeat-set budget, power-source transition, heavy external CPU contention, and thermal safety limits when exposed). A single eligible calibration session starts a `PROVISIONAL` candidate; promotion to a frozen `VALIDATED` reference requires three eligible calibration sessions on separate UTC dates with matching hardware epoch, workload version/config, OS family, power source, profile, and cache mode. Use `--recalibrate` to start a replacement candidate while keeping the active validated reference intact until the replacement validates.

`benchmark --tier quick` evaluates the current context against a compatible active reference without altering the frozen reference. Three eligible evaluation sessions on separate UTC dates above `max(10%, 3 * scaled MAD / M)` emit `CPU-001` (`MEASURED_REGRESSION`); a normal eligible evaluation resets the streak and resolves an open finding, while ineligible runs do not count and streaks expire after 30 days. Missing thermal coverage is recorded explicitly and lowers finding confidence. Existing v1 and v2 SQLite history databases are backed up and verified before migrating to v3.

## Watch foreground memory

```sh
unfalter watch --duration 5 --json
```

`watch` ships in the default `0.2.0` CLI build. It streams one sample per second to stdout for `1–600` seconds (default `60`), creates no local state, and exits on completion or cancellation. On Windows it reports `windows.memory.available_bytes` from `GlobalMemoryStatusEx`; on Linux it reports `linux.memory.psi.some.avg10` from `/proc/pressure/memory` (`interval_seconds: 10`). See the [foreground memory watch guide](docs/experimental-watch.md).

## JSON contract

`check --json` writes one object with `schema_version`, `request_id`, `status`, and either `data` or `error`. Version 1 uses `ok` when all observations are valid and `partial` when at least one is valid. `data.observations` includes source, UTC sample time, capability, quality, and an ID. Valid measurements contain the ratio in `value` and the input counts and unit. Unusable measurements contain a reason and omit numeric fields. Findings link to observation IDs. The output omits device paths, serials, usernames, and host identifiers.

Exit `0` covers complete or partial results, `2` invalid arguments, `3` permission-only blockers, `4` unsupported operations or measurements, `5` busy history, `6` unmet preconditions such as no history or an existing report file, and `7` runtime or storage failure. Native sampling has a three-second deadline. When it expires, completed evidence remains available.

## Verify a change

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo test --locked
cargo test --locked --all-features
cargo build --locked --release
cargo deny --locked --manifest-path crates/unfalter-cli/Cargo.toml check advisories licenses
```

The last command requires `cargo-deny`. CI checks advisories and licenses for both target dependency graphs.

The pull-request workflow defines these checks on Windows and Ubuntu with separate native x86-64 targets, plus archive, CycloneDX 1.5 SBOM, SHA-256 checksum, and offline install/uninstall verification via `packaging/package.py`. Windows builds `unfalter.exe` and Linux builds `unfalter`. Synthetic inputs and expected outputs are in `tests/fixtures/machine-check.json` and `tests/fixtures/baseline-maturity.json`, and release and reference docs live in `SECURITY.md` and `docs/`. Native CLI tests exercise live system-volume and foreground-memory evidence and verify that `check`, `watch`, and `status` leave empty state directories unchanged.

For the Windows and Linux desktop candidate build instructions, see the [desktop guide](desktop/README.md).

### Platform coverage

Machine Check, local history, offline HTML reports, opt-in scheduling, manual CPU calibration (`calibrate`, `benchmark --tier quick`, `status`), and foreground memory watch (`watch`) are implemented and shipped in `0.2.0` for Windows and Linux, with hosted CI passing on `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` (VM runtime coverage).

On Windows 11, Machine Check volume and battery probes were verified against `DriveInfo` and `powercfg`. Physical scheduler tests covered live AC and battery firings, Modern Standby, sign-out, and clean removal. Unsandboxed 30-run collector overhead and `cpu.quick` repeatability were measured on both AC and battery. `watch` passes unit and native CLI tests on Windows; post-release testing on lower-spec hardware (e.g., Core i5 U-series / 12 GB RAM) remains pending. See the [compatibility matrix](docs/compatibility-matrix.md) for the scheduler observations.

Native Linux runs on physical hardware were verified on Fedora 45 (x86_64, Intel i7-14650HX, kernel 7.3.4-300.fc45):

- **Volume** (`linux.statvfs`): `available_ratio` cross-checked byte-exact against `df -B1 -P /`; DISK-001 raised correctly at 9.4% available.
- **Battery** (`linux.power_supply`): `energy_full`/`energy_full_design` read from `BAT1`, cross-checked byte-exact against sysfs; BAT-001 raised correctly at 77.7% of design capacity.
- **Temperature**: `linux.hwmon` via `acpitz`; `coretemp`/`k10temp` and `linux.thermal_zone` fallback available on other hardware.
- **History**: SQLite WAL, schema v2, 48 h retention, lock contention, and `0700` state directory all verified.
- **Scheduler**: `schedule enable`, `schedule disable`, and `schedule status` verified. System-provided service drop-ins (e.g. Fedora's `/usr/lib/systemd/user/service.d/10-timeout-abort.conf`) are now correctly ignored rather than treated as a user conflict. Live timer sleep/resume behavior remains pending.
- **Calibration**: `cpu.quick` median ~123 ms on this hardware; eligible context, thermal coverage, and baseline maturity progression verified.
- **Watch**: `linux.memory.psi.some.avg10` unit and CLI tests pass on Linux CI; physical Fedora PSI comparison against captured `/proc/pressure/memory` kernel samples remains pending.

Physical Ubuntu LTS hardware validation is deferred. Recovery (`plan`, `apply`, `undo`, `recover`) remains developer-only behind `--features recovery-lab` and is excluded from default `0.2.0` release builds because PowerToys failed the task permissions/ACL policy check and Auto Dark Mode remains unverified (not installed), while authorization, journal, and undo checks are preserved intact (see [recovery development](docs/recovery-beta.md)). Isolated Windows VM recovery validation remains pending.

For device validation, run `unfalter check --json` as a standard user and record the OS version, source, quality, and reference result. On Linux, compare the volume observations with `df -B1 -P /` and compare each reported battery capacity pair with matched design and full-charge values in the same unit. A machine without a battery verifies coverage reporting. A physical device with a supported battery verifies the capacity readings.

### Workspace boundaries

Develop features in this Cargo workspace. Start the native implementation on Windows, then implement the Linux adapter for the same feature. Document Linux work that is still pending alongside the feature.

`unfalter-core` owns the shared models, normalization, and diagnostic rules. `unfalter-cli` owns orchestration, the shared SQLite store, and the shared report renderer. Native calls, source identifiers, and state paths live in the conditionally compiled `platform` adapters. New statistics should use the shared evidence model.
