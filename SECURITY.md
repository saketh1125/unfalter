# Security Policy

## Scope and Release Boundaries

Unfalter `0.2.0` runs entirely as a standard unprivileged user with no background daemon, no network listener, no auto-update mechanism, and no system mutation handlers in default release builds.

- `check`, `watch`, `status`, and `export` are read-only and never create local history databases.
- `schedule enable` / `disable` manage only Unfalter's own current-user Task Scheduler task or `systemd --user` units.
- Experimental recovery commands (`recovery-lab`) remain developer-only and excluded from default release builds while preserving authorization, journal, and undo checks.
- Shareable exports and HTML reports omit device paths, raw serials, usernames, hostnames, and free-form command lines, and HTML reports use a strict `default-src 'none'; style-src 'unsafe-inline'` Content Security Policy with zero external assets or scripts.
- CLI releases publish a signed checksum manifest and verified SHA-256 checksums.

## Verifying Public Release Downloads

CLI release assets include a Windows x86-64 ZIP, Linux x86-64 `tar.gz`, CycloneDX SBOMs, and an optional Debian `amd64` package. Download `SHA256SUMS` and `SHA256SUMS.sigstore.json` from the same GitHub Release. Verify the manifest with GitHub CLI.

```sh
gh attestation verify SHA256SUMS --repo saketh1125/unfalter --bundle SHA256SUMS.sigstore.json
```

The Sigstore attestation authenticates `SHA256SUMS`. Verify each download against its exact filename and digest in that manifest before use. The Windows executable and Linux packages have no native code or package signatures. See the [installation guide](docs/install-and-uninstall.md#offline-installation) for platform-specific checks.

## Code signing policy

The Windows desktop release publishes an unsigned MSI, a SHA-256 checksum, and a GitHub build attestation for the installer itself. The stable MSI uses the original attestation from the build that produced it. Verify the download using the instructions on the [Windows release](https://github.com/saketh1125/unfalter/releases/tag/v0.3.8-windows). Windows publisher trust uses Authenticode.

The project is applying for free code signing through SignPath.io and SignPath Foundation. The repository owner, [saketh1125](https://github.com/saketh1125), is responsible for approving signing requests and reviewing outside contributions. Provider attribution will be added after approval.

Diagnostics and history stay local. If you request AI cleanup advice, Unfalter sends eligible category summaries to the provider you select. That provider's privacy policy applies. The Windows installer can request the WebView2 runtime from Microsoft if needed. [Microsoft privacy statement](https://www.microsoft.com/privacy/privacystatement)

## Supported Versions

| Version | Status |
| --- | --- |
| `0.3.8` | Current desktop release for Windows and Linux |
| `0.3.8-preview.1` | Superseded Windows desktop preview |
| `0.2.x` | Current CLI release |
| `0.1.0-preview.*` | Superseded preview |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities.

Report vulnerabilities privately using GitHub Security Advisories on `https://github.com/saketh1125/unfalter/security/advisories/new` (or contact the repository maintainer privately via GitHub). Include:

- Affected command, platform, OS version, and commit/release version.
- Steps to reproduce or a minimal proof of concept.
- Potential impact (for example, privilege boundary, symlink/path handling, SQLite safety, or HTML/JSON injection).

We will acknowledge reports, investigate promptly, and coordinate a fix before public disclosure.
