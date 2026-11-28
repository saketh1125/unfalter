# Offline Install, Uninstall, and Data Disclosure

## Local Data Locations

Unfalter keeps no background daemon and makes no network requests. Local state is created only when you explicitly run `collect`, `calibrate`, `benchmark`, or `schedule enable` (`check`, `watch`, `status`, and `export` are read-only and create no local history):

- **Windows:** `%LOCALAPPDATA%\Unfalter\` (`history.sqlite3`, `-wal`/`-shm`, `collect.lock`, and verified pre-migration backups `history.v*-backup.sqlite3`).
- **Linux:** `$XDG_STATE_HOME/unfalter/` (falling back to `~/.local/state/unfalter/`) with `0700` directory permissions, plus user systemd unit files under `$XDG_CONFIG_HOME/systemd/user/` (or `~/.config/systemd/user/`).

Both platforms enforce local WAL-capable filesystems and reject network shares (`UNC`/`DRIVE_REMOTE`, NFS/SMB/CIFS/FUSE).

## Scheduling Disclosure & No-Auto-Update Policy

- Scheduling is **strictly opt-in** (`unfalter schedule enable`) and runs as the current user with least privilege (`InteractiveToken` / `systemd --user`).
- Wake from suspend is disabled (`WakeToRun=false` / `WakeSystem=no`), catch-up replay is disabled (`StartWhenAvailable=false` / `Persistent=no`), and each scheduled run is capped at 15 seconds.
- Unfalter has **no auto-updater** and never checks for updates or phones home. Upgrades replace the binary manually and run verified SQLite migrations on the next write.

## Offline Installation

1. From the same GitHub Release (e.g. `v0.2.0`), download the Windows x86-64 ZIP or Linux x86-64 `tar.gz`. A Debian-format `amd64` package is also available for Ubuntu 24.04. Download `SHA256SUMS` and `SHA256SUMS.sigstore.json` into the same directory. CycloneDX SBOMs are available for both targets. Release builds exclude developer-only `recovery-lab` commands.
2. From that directory, verify the signed checksum manifest with GitHub CLI before trusting any checksums.

   ```sh
   gh attestation verify SHA256SUMS --repo saketh1125/unfalter --bundle SHA256SUMS.sigstore.json
   ```

   For fully offline verification, prepare a [trusted root file](https://cli.github.com/manual/gh_attestation_trusted-root) in advance and add `--custom-trusted-root PATH` to the command. The Sigstore attestation authenticates the manifest. The Windows executable and Linux packages have no native code or package signatures.
3. Check the SHA-256 digest for each downloaded release file you intend to use. Proceed only after the attestation verifies and the digests match.
   - **Linux** — Run `sha256sum --ignore-missing --check SHA256SUMS` and confirm the exact archive, package, or SBOM you downloaded reports `OK`.
   - **Windows PowerShell** — Run `Get-FileHash -LiteralPath '.\YOUR-DOWNLOADED-FILENAME' -Algorithm SHA256`, replacing the placeholder with the exact filename. Compare the digest with the `SHA256SUMS` entry for that filename. Hexadecimal letter case may differ.
4. Install the verified artifact for your platform.
   - **Windows ZIP** — Extract `unfalter.exe` to a fixed local folder such as `%LOCALAPPDATA%\Programs\Unfalter\` and optionally add that folder to your user `PATH`.
   - **Linux tarball** — Extract `unfalter` from the archive and place it in `~/.local/bin/`.
   - **Debian package** — Run `sudo dpkg --install ./YOUR-DOWNLOADED-FILENAME.deb` with the exact package filename from the release.

## Clean Uninstall (Zero Leftover Jobs)

1. Remove any opt-in scheduled job **as the same user** before deleting the binary:
   ```sh
   unfalter schedule disable
   unfalter schedule status --json
   ```
   Confirm `"state": "absent"`.
2. Remove the installed binary or package:
   - **Windows ZIP** — Delete `unfalter.exe` from its install directory.
   - **Linux tarball** — Delete `unfalter` from its install directory.
   - **Debian package** — Run `sudo apt remove unfalter`.
3. *(Optional)* Remove retained local history if you do not want to keep it:
   - **Windows:** `Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Unfalter"`
   - **Linux:** `rm -rf "${XDG_STATE_HOME:-$HOME/.local/state}/unfalter"`
