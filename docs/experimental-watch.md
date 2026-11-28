# Foreground Memory Watch

Unfalter `0.2.0` ships the bounded foreground memory `watch` command on Windows and Linux. It streams observations to stdout without creating or mutating local state.

```sh
unfalter watch --duration 5 --json
# or from source:
cargo run --locked --bin unfalter -- watch --duration 5 --json
```

Duration defaults to 60 seconds and accepts 1–600 seconds. Samples stream once per second to stdout. The process exits cleanly on completion or exits with code `7` (`CANCELLED`) on cancellation. JSON mode writes one Schema v1 object per line.

## Metric decision

`linux.memory.psi.some.avg10` is the system-wide percentage of time in which at least one task stalled on memory, using the kernel's ten-second rolling average from `/proc/pressure/memory` (`source`: `linux.proc_pressure_memory`, `interval_seconds: 10`). The one-second sample cadence describes how often Unfalter reads the value. The ten-second interval describes the kernel's metric. A valid zero is evidence of zero reported pressure. Missing, denied, and invalid reads retain typed coverage.

`windows.memory.available_bytes` is the bytes of physical memory immediately available for reuse in a point-in-time `GlobalMemoryStatusEx` reading (`source`: `windows.global_memory_status_ex`). The JSON omits `interval_seconds` for this metric. Windows and Linux expose independently named measurements under specification §§05–07 and ADRs 004–005. [Microsoft memory status API](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/ns-sysinfoapi-memorystatusex) · [Linux kernel PSI](https://docs.kernel.org/accounting/psi.html)

## Verification status

Unit tests cover invalid Windows memory counts and malformed Linux PSI input. Native CLI tests (`crates/unfalter-cli/tests/watch.rs`) run by default in CI and check the streamed schema and zero state writes on Windows and Linux. Physical Fedora PSI comparison with captured `/proc/pressure/memory` kernel samples, physical Ubuntu LTS hardware evidence, and post-release lower-spec hardware checks remain pending/deferred.
