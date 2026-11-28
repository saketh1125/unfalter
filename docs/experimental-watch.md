# Foreground Memory Watch

The first Phase 5 extension is an opt-in foreground measurement of system memory pressure on Linux. It implements the specification's bounded `watch` command without adding a background job, finding, or history schema.

```sh
cargo run --locked --features experimental-watch --bin unfalter -- watch --duration 5 --json
```

Duration defaults to 60 seconds and accepts 1–600 seconds. Samples stream once per second to stdout. The process exits on cancellation. JSON mode writes one v1 object per line. On Windows, the experimental command reports `UNSUPPORTED` (exit 4).

## Metric decision

`linux.memory.psi.some.avg10` is the system-wide percentage of time in which at least one task stalled on memory, using the kernel's ten-second rolling average from `/proc/pressure/memory`. The one-second sample cadence describes how often Unfalter reads the value. The ten-second interval describes the kernel's metric. A valid zero is evidence of zero reported pressure. Missing, denied, and invalid reads retain typed coverage.

Use the fixed kernel source as the current user. Keep the scope separate from Windows hard-fault observations, cumulative PSI rates, and sustained-memory-pressure findings. The metric decision implements the boundary in specification §§05–07 and ADRs 004–005. See the [Linux kernel PSI documentation](https://docs.kernel.org/accounting/psi.html).

## Verification gate

Parser fixtures compare values from exact captured inputs and cover zero, range limits, missing fields, duplicates, oversize input, and read failures. The native CLI test checks the streamed schema and zero state writes on runners that expose PSI. Record a physical Fedora comparison with the same captured kernel samples before claiming device support. Ubuntu LTS hardware evidence remains deferred. The default release build excludes this experimental command.
