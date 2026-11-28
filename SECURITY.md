# Security Policy

## Scope and Preview Boundaries

Unfalter's read-only preview (`0.1.0`) runs entirely as a standard unprivileged user with no background daemon, no network listener, no auto-update mechanism, and no system mutation handlers.

- `check`, `status`, and `export` are read-only and never create local history databases.
- `schedule enable` / `disable` manage only Unfalter's own current-user Task Scheduler task or `systemd --user` units.
- Shareable exports and HTML reports omit device paths, raw serials, usernames, hostnames, and free-form command lines, and HTML reports use a strict `default-src 'none'; style-src 'unsafe-inline'` Content Security Policy with zero external assets or scripts.
- Unsigned CI or local builds are developer-only; public releases require signed manifests and verified SHA-256 checksums.

## Supported Versions

| Version | Status |
| --- | --- |
| `0.1.x` (main / preview) | Active development |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities.

Report vulnerabilities privately using GitHub Security Advisories on `https://github.com/saketh1125/unfalter/security/advisories/new` (or contact the repository maintainer privately via GitHub). Include:

- Affected command, platform, OS version, and commit/release version.
- Steps to reproduce or a minimal proof of concept.
- Potential impact (for example, privilege boundary, symlink/path handling, SQLite safety, or HTML/JSON injection).

We will acknowledge reports, investigate promptly, and coordinate a fix before public disclosure.
