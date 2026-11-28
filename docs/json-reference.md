# Unfalter JSON & CLI Contract Reference (Schema v1)

Every machine-readable response (`--json`) emits one JSON object on `stdout` (diagnostics go strictly to `stderr`):

```json
{
  "schema_version": 1,
  "request_id": "<hex-timestamp>-<hex-pid>",
  "status": "ok | partial | skipped | error",
  "data": { ... },
  "error": { "code": "...", "message": "..." }
}
```

Exactly one of `data` or `error` is present (errors on `check` may also include `observations`).

## Exit Codes

| Exit | Meaning | Examples |
| --- | --- | --- |
| `0` | Success (`ok`, `partial`, or intentional scheduled `skipped`) | Valid/partial `check`, completed `collect`/`calibrate`/`benchmark`, scheduled `not_due` skip |
| `2` | Invalid arguments or usage (`INVALID_INPUT`) | Conflicting flags (`--json --html`), unknown option |
| `3` | Permission denied (`PERMISSION_DENIED`) | All probes denied, restricted Task Scheduler COM, unwritable destination |
| `4` | Unsupported (`UNSUPPORTED`, `UNSUPPORTED_TIER`, `UNSUPPORTED_STORAGE`, `SCHEDULER_UNAVAILABLE`) | `--tier standard`/`deep`, network/FUSE state storage, non-systemd container |
| `5` | History busy (`HISTORY_BUSY`) | `collect.lock` held by another writer or blocked WAL checkpoint |
| `6` | Failed precondition | `NO_HISTORY`, `OUTPUT_EXISTS`, `BASELINE_ALREADY_VALIDATED`, `SCHEDULER_CONFLICT`, `INCOMPATIBLE_HISTORY` |
| `7` | Runtime, cancellation, safety abort, or storage failure | `CANCELLED`, `SAFETY_ABORT_*`, `BUDGET_EXCEEDED`, `STORAGE_FULL`, `MIGRATION_BACKUP_FAILED`, `NO_USABLE_EVIDENCE` |

## Commands & Payloads

- `unfalter check [--json | --html]`: Live unprivileged Machine Check (`observations` + `findings` with `DISK-001` / `BAT-001`). Writes no state.
- `unfalter watch [--duration <1..=600>] [--json]`: Streams bounded foreground memory observations once per second to `stdout` (default `60` seconds) without writing local state. Emits one Schema v1 JSON object per line (`windows.memory.available_bytes` on Windows; `linux.memory.psi.some.avg10` with `interval_seconds: 10` on Linux). Exits `0` on completion or `7` (`CANCELLED`) on signal cancellation.
- `unfalter collect --tier light [--json]` (`--scheduled` internal): Saves one `run_id` and its `observations` atomically under `collect.lock`, pruning `runs` older than 48 hours. When `--scheduled`, records launch/skip counts in `scheduler_stats`.
- `unfalter export --json`: Emits the latest saved snapshot (`run_id`, `sampled_at_utc`, `observations`, `findings`) without probing or mutating state.
- `unfalter report --output <file>`: Atomically writes a self-contained offline HTML report from the latest saved snapshot (`O_EXCL` / `persist_noclobber`; never overwrites an existing file).
- `unfalter schedule enable|disable|status [--json]`: Manages Unfalter's current-user 5-minute light job (`WakeToRun=false`, `WakeSystem=no`, 15 s execution limit) and reports `job` state plus persisted `telemetry` (`launch_count`, `work_saved_count`, `skipped_not_due_count`, `skipped_no_session_count`) when available.
- `unfalter calibrate [--tier quick] [--recalibrate] [--json]`: Runs 5 repeats of `cpu.quick` v1 (`fixed-mix-150m-v1`) under cancellation, 30 s set budget, power-transition, contention (`> 70%`), and thermal (`>= 95 °C`) gates. Promotes `UNCALIBRATED -> PROVISIONAL -> VALIDATED` after 3 eligible sessions on separate UTC dates with matching `BaselineKey`.
- `unfalter benchmark --tier quick [--json]`: Evaluates 5 repeats against a compatible active `VALIDATED` reference (emitting `CPU-001` after 3 eligible evaluation sessions on separate UTC dates above `max(10%, 3 * scaled MAD / M)`, resetting on normal eligible runs, and expiring pending streaks after 30 days).
- `unfalter status [--json]`: Read-only view of history availability, `scheduler_telemetry`, current context, and `baseline` maturity. Never creates state directories or database files.

> Developer-only recovery commands (`plan`, `apply`, `undo`, `recover`) are gated behind `--features recovery-lab` and excluded from `0.2.0` release builds.

## Privacy & Redaction Rules

Shareable JSON and HTML outputs exclude usernames, hostnames, machine GUIDs, raw drive letters/device paths, raw hardware serials, and free-form command lines. Hardware epochs use normalized architecture, logical core count, and generic CPU model string only.
