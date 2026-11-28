# Foreground Memory Watch

The first Phase 5 extension is an opt-in foreground memory watch on Windows and Linux. It follows the specification's bounded `watch` command and streams observations to stdout.

```sh
cargo run --locked --features experimental-watch --bin unfalter -- watch --duration 5 --json
```

Duration defaults to 60 seconds and accepts 1–600 seconds. Samples stream once per second to stdout. The process exits on cancellation. JSON mode writes one v1 object per line.

## Metric decision

`linux.memory.psi.some.avg10` is the system-wide percentage of time in which at least one task stalled on memory, using the kernel's ten-second rolling average from `/proc/pressure/memory`. The one-second sample cadence describes how often Unfalter reads the value. The ten-second interval describes the kernel's metric. A valid zero is evidence of zero reported pressure. Missing, denied, and invalid reads retain typed coverage.

`windows.memory.available_bytes` is the bytes of physical memory immediately available for reuse in a point-in-time `GlobalMemoryStatusEx` reading. The JSON omits the rolling interval for this metric. Windows and Linux expose independently named measurements under specification §§05–07 and ADRs 004–005. [Microsoft memory status API](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/ns-sysinfoapi-memorystatusex) · [Linux kernel PSI](https://docs.kernel.org/accounting/psi.html)

## Verification gate

Tests cover invalid Windows memory counts and malformed Linux PSI input. Native CLI tests check the streamed schema and zero state writes on Windows and Linux. Record a physical Fedora comparison with the same captured kernel samples before claiming device support. Ubuntu LTS hardware evidence remains deferred. The developer build enables the command with `experimental-watch`.
