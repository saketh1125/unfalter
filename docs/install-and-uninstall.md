# Offline Install, Uninstall, and Data Disclosure

## Local Data Locations

Unfalter keeps no background daemon and makes no network requests. Local state is created only when you explicitly run `collect`, `calibrate`, `benchmark`, or `schedule enable`:

- **Windows:** `%LOCALAPPDATA%\Unfalter\` (`history.sqlite3`, `-wal`/`-shm`, `collect.lock`, and verified pre-migration backups `history.v*-backup.sqlite3`).
- **Linux:** `$XDG_STATE_HOME/unfalter/` (falling back to `~/.local/state/unfalter/`) with `0700` directory permissions, plus user systemd unit files under `$XDG_CONFIG_HOME/systemd/user/` (or `~/.config/systemd/user/`).

Both platforms enforce local WAL-capable filesystems and reject network shares (`UNC`/`DRIVE_REMOTE`, NFS/SMB/CIFS/FUSE).

## Scheduling Disclosure & No-Auto-Update Policy

- Scheduling is **strictly opt-in** (`unfalter schedule enable`) and runs as the current user with least privilege (`InteractiveToken` / `systemd --user`).
- Wake from suspend is disabled (`WakeToRun=false` / `WakeSystem=no`), catch-up replay is disabled (`StartWhenAvailable=false` / `Persistent=no`), and each scheduled run is capped at 15 seconds.
- Unfalter has **no auto-updater** and never checks for updates or phones home. Upgrades replace the binary manually and run verified SQLite migrations on the next write.

## Offline Installation

1. Verify the artifact checksum against `SHA256SUMS` (and signature when published):
   - **Linux:** `sha256sum -c SHA256SUMS`
   - **Windows PowerShell:** `Get-FileHash .\unfalter-*.zip -Algorithm SHA256`
2. Install from the verified archive or native package:
   - **Windows (portable zip):** Extract `unfalter.exe` to a fixed local folder (e.g. `%LOCALAPPDATA%\Programs\Unfalter\unfalter.exe`) and optionally add it to your user `PATH`.
   - **Windows (MSI):** `msiexec /i unfalter-<version>-x86_64.msi`
   - **Fedora / RPM:** `sudo dnf install ./unfalter-<version>-1.x86_64.rpm` (or place `unfalter` from the tarball in `~/.local/bin/unfalter`).
   - **Ubuntu / Debian:** `sudo apt install ./unfalter_<version>_amd64.deb` (or place `unfalter` from the tarball in `~/.local/bin/unfalter`).

## Clean Uninstall (Zero Leftover Jobs)

1. Remove any opt-in scheduled job **as the same user** before deleting the binary:
   ```sh
   unfalter schedule disable
   unfalter schedule status --json
   ```
   Confirm `"state": "absent"`.
2. Remove the installed binary or package:
   - **Windows zip:** Delete `unfalter.exe` from its install directory.
   - **Windows MSI:** `msiexec /x unfalter-<version>-x86_64.msi` (or Settings → Installed apps).
   - **RPM:** `sudo dnf remove unfalter`
   - **DEB:** `sudo apt remove unfalter`
3. *(Optional)* Remove retained local history if you do not want to keep it:
   - **Windows:** `Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Unfalter"`
   - **Linux:** `rm -rf "${XDG_STATE_HOME:-$HOME/.local/state}/unfalter"`
