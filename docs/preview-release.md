# Unfalter 0.1.0 read-only preview

Unfalter is a local-first diagnostics utility for Windows and Linux. This read-only preview inspects system conditions under a standard user account. You can save local history, export a snapshot, or enable scheduled collection explicitly. Unfalter runs without a background daemon or automatic updates.

## What’s included

- **Machine Check** reports available space on the system volume and battery capacity where the operating system exposes it. Run `unfalter check` for a quick check, or add `--json` or `--html` for structured output. A check creates no local history.
- **Local history and reports** let you save a snapshot with `unfalter collect --tier light`, export the latest saved snapshot with `unfalter export --json`, or write it to a self-contained HTML report with `unfalter report --output saved-report.html`.
- **Opt-in collection** runs a current-user task in Windows Task Scheduler or a `systemd --user` timer on Linux. Use `unfalter schedule enable` to register it and `unfalter schedule disable` to remove it. Scheduled jobs are configured with wake and catch-up replay disabled.
- **Manual CPU baseline** uses `unfalter calibrate` to build a device-specific reference over eligible sessions on separate days. `unfalter benchmark --tier quick` evaluates an eligible sample against a compatible validated reference.

Recovery actions and the experimental watch command are excluded from this build.

## Platform evidence

| Platform | Evidence |
| --- | --- |
| Windows 11 x86-64 | Machine Check and Task Scheduler tested on physical hardware. Scheduler evidence covers registration, AC and battery firings, Modern Standby, sign-out, and removal. |
| Fedora 45 x86-64 | Physical hardware checks covered Machine Check, local history, CPU baseline, and user timer registration, status, and removal. Published evidence for live timer behavior across sleep and resume is pending. |
| Ubuntu 24.04 x86-64 | Hosted VM evidence. Physical Ubuntu hardware validation is deferred. |

## Downloads and verification

- Windows x86-64 portable ZIP
- Linux x86-64 `tar.gz`
- Debian-format `amd64` package, tested on Ubuntu 24.04
- CycloneDX SBOMs for Windows and Linux
- `SHA256SUMS` and its signed Sigstore attestation bundle, `SHA256SUMS.sigstore.json`

The release workflow extracts and runs both archives on their native platforms. It checks Machine Check, offline reports, saved-history export, and removal. It also installs, runs, and removes the Debian package on Ubuntu 24.04.

Before extracting or installing, download the manifest and bundle from the same GitHub Release as your chosen asset. From the download directory, verify the manifest with GitHub CLI.

```sh
gh attestation verify SHA256SUMS --repo saketh1125/unfalter --bundle SHA256SUMS.sigstore.json
```

Once verification succeeds, compare your download’s SHA-256 digest with the entry for its exact filename in `SHA256SUMS`. On Linux, run `sha256sum --ignore-missing --check SHA256SUMS` and confirm the chosen file reports `OK`. On Windows, use PowerShell’s `Get-FileHash -Algorithm SHA256` on the downloaded file and compare the result with the manifest. The signature covers the checksum manifest. The Windows executable and Linux packages have no native code or package signatures.
