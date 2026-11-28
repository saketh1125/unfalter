# Security Policy

## Scope and Release Boundaries

Unfalter `0.2.0` runs entirely as a standard unprivileged user with no background daemon, no network listener, no auto-update mechanism, and no system mutation handlers in default release builds.

- `check`, `watch`, `status`, and `export` are read-only and never create local history databases.
- `schedule enable` / `disable` manage only Unfalter's own current-user Task Scheduler task or `systemd --user` units.
- Experimental recovery commands (`recovery-lab`) remain developer-only and excluded from default release builds while preserving authorization, journal, and undo checks.
- Shareable exports and HTML reports omit device paths, raw serials, usernames, hostnames, and free-form command lines, and HTML reports use a strict `default-src 'none'; style-src 'unsafe-inline'` Content Security Policy with zero external assets or scripts.
- Unsigned CI or local builds are developer-only; public releases require signed manifests and verified SHA-256 checksums.

## Verifying Public Release Downloads

Public release assets include a Windows x86-64 ZIP, Linux x86-64 `tar.gz`, CycloneDX SBOMs, and an optional Debian `amd64` package. Download `SHA256SUMS` and `SHA256SUMS.sigstore.json` from the same GitHub Release. Verify the manifest with GitHub CLI.

```sh
gh attestation verify SHA256SUMS --repo saketh1125/unfalter --bundle SHA256SUMS.sigstore.json
```

The Sigstore attestation authenticates `SHA256SUMS`. Verify each download against its exact filename and digest in that manifest before use. The Windows executable and Linux packages have no native code or package signatures. See the [installation guide](docs/install-and-uninstall.md#offline-installation) for platform-specific checks.

## Supported Versions

| Version | Status |
| --- | --- |
| `0.2.x` | Current release / active development |
| `0.1.0-preview.*` | Superseded preview |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities.

Report vulnerabilities privately using GitHub Security Advisories on `https://github.com/saketh1125/unfalter/security/advisories/new` (or contact the repository maintainer privately via GitHub). Include:

- Affected command, platform, OS version, and commit/release version.
- Steps to reproduce or a minimal proof of concept.
- Potential impact (for example, privilege boundary, symlink/path handling, SQLite safety, or HTML/JSON injection).

We will acknowledge reports, investigate promptly, and coordinate a fix before public disclosure.
