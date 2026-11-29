# Unfalter desktop

Unfalter Desktop opens to a live local overview. Select a card or a sidebar item to inspect the readings behind it.

- **Storage** shows system volume capacity, individual physical drives, and health, wear, temperature, powered-on hours, power cycles, and discard support when the device exposes them. Windows reads NVMe telemetry through the storage driver. Linux adds SMART telemetry when `smartctl` is present, the device is active, and the user already has read access.
- **Battery** shows current charge and capacity health separately, with per-pack cycle counts, charging state, and design capacity when available.
- **Performance** shows a foreground memory chart. Windows reports available physical memory. Linux reports memory pressure with a 10-second kernel averaging window. Sampling stops when you leave the view.
- **Export HTML** saves the displayed scan as a self-contained system report. It preserves any existing destination file.
- **History** saves the displayed Machine Check to the CLI's local store. Compare a current reading with a retained earlier snapshot and see the CPU baseline for the current operating context. Snapshot history uses the CLI's 48-hour retention. Calibrations and scheduled collection remain available through the CLI.

In **Storage → Free up storage**, scan for temporary files and supported browser, desktop app, and package download caches. Review the estimated size and file count for each category. Select categories and confirm **Clean selected** in the system dialog. Unfalter permanently removes the eligible files from that scan and reports files and logical bytes removed, plus any files skipped. Related apps can recreate their caches. User documents, downloads, model libraries, and application profiles are outside the cleanup locations.

The cleanup result shows the change in system drive free space when both measurements are available. This volume measurement can also reflect other apps' disk activity. In **Storage → Folder usage**, choose a local folder to see large immediate subfolders. Scan again to compare two complete scans. The comparison keeps the preceding scan for the selected folder in memory, excludes links and child mounts, and reports logical file sizes.

**AI cleanup advice** is optional. Run a cleanup scan, then set the API format, base URL, model ID, and API key. OpenAI-compatible Chat Completions, Anthropic Messages, and the Gemini API are supported. Enter the provider base URL through its API-version prefix, such as `/v1`, with a model and key from that provider. Nonlocal endpoints require HTTPS. Loopback endpoints can use HTTP and omit the key. Unfalter sends eligible category names, IDs, file counts, and size totals only when you select **Analyze cleanup options**. The key stays in this view for the session and is sent to your configured endpoint. Advice is advisory text. File selection and cleanup require the existing confirmation.

On Linux, if another app changes a cache entry during cleanup and prevents its restoration, Unfalter preserves the file and shows the recovery folder in Storage. The folder retains the file's original name. Recovery files stay outside future cleanup selections.

In **Processes**, sort by resident RAM, search by app, PID, or executable path, and filter to review flags or eligible apps. Expand **Process details** to see the executable and parent PID when available. **End process** asks you to confirm a specific process, then rechecks its identity and eligibility. System and other protected processes stay view-only. Review flags identify background apps or unusual observed paths. A process can restart if its launcher remains active, and a stop request can discard unsaved work.

Open **Startup & Background** to search startup and sign-in configuration. Windows reads supported Run and RunOnce registry keys, Startup folders, and visible sign-in tasks. A direct executable match shows that the current account has a matching process running. The startup source remains configuration evidence. Linux reads XDG autostart entries and enabled systemd user units visible to the current user. Expand **Source coverage** for partial or unavailable sources. Use **View running processes** for a live process list. On Windows, **Open Windows Startup Apps** opens the system settings. Linux inventory is read-only.

The opt-in Windows **Recovery Lab** preview adds **Disable task**, **Undo disable**, and **Check pending recovery** for the single disposable current-user logon task described in the recovery lab guide. Disable and Undo each open an owned Windows confirmation and verify the task before and after changing its enabled flag. The local journal retains a verified undo across restarts. Checking an interrupted change reads the task without toggling it. The standard installer shows the read-only startup inventory.

On Windows and Linux, open **Performance → Record slowdown → Record before** and reproduce the slowdown. Make one change, then select **Record after** and repeat the same activity on the same power source. Each capture takes about 30 seconds. Both platforms compare available CPU, RAM, disk latency, and observed process peaks. Windows also reports memory commit and pages read from disk. Linux shows memory and I/O stall time for each interval and pages swapped in. Select **Before timeline** or **After timeline** to inspect individual intervals. Missing readings stay unavailable. Deltas require at least two valid readings per metric on each side, matching known power sources, and capture lengths within five seconds. Treat differences as observations from the two recordings.

Completed recordings stay in memory while the dashboard is open, including when you use Storage or Processes between captures. Closing the dashboard ends the recording session. **Cancel recording** or leaving Performance discards only the active recording. **Clear recordings** resets the pair. **Start new comparison** replaces the pair when the new Before finishes.

The main diagnostics work offline and run as a standard user. In **Battery**, start a foreground watch to see charge or discharge power in watts where the device exposes it. Leaving Battery stops sampling. The Windows SleepStudy report uses the system's Modern Standby support and requires administrator privileges for generation. Unfalter leaves elevation to the user and provides Windows instructions when needed. Use the Storage view to open Windows Optimize Drives for SSD TRIM and HDD defragmentation. On Linux the view shows `fstrim.timer` status where available and opens GNOME Disks when installed. Drive changes remain in the system tools.

On Linux, select **Performance → Linux system health → Read system health** for the kernel's 10-second CPU, memory, and I/O pressure averages. The panel also shows available RAM, swap usage, active zram swap and its memory cost, a thermal reading, and the exposed power profile or CPU governor. Readings are collected when requested. **Storage → Drive maintenance** shows the root filesystem's reported online discard mode separately from the periodic TRIM timer. The filesystem and mount option also appear in the HTML report.

The dashboard bundles the Latin Roboto Mono variable font for offline use. Other glyphs use the system monospace fallback. The [font license](licenses/Roboto-Mono-OFL.txt) is included in the installers.

## Windows taskbar monitor

Click the Unfalter icon near the clock to open the native **System monitor**. Windows may put the icon under **Show hidden icons**. You can also open the panel from the dashboard sidebar. It shows CPU activity, the busiest reported GPU engine, physical RAM usage, system drive free space, battery charge, and uptime. It updates every four seconds while open and marks missing readings unavailable. Click the icon again, press Escape, or close the panel to stop sampling. Drive and battery health details are in the dashboard.

**Open dashboard** returns to the full app. Closing the dashboard releases its WebView2 window and keeps the tray icon available. Right-click the icon and choose **Quit Unfalter** to exit completely. Unfalter does not register itself to start with Windows.

## Build the Windows MSI

Use Node 24.11.0, the workspace Rust toolchain, and a Visual Studio x64 developer shell with the desktop C++ tools. MSI bundling uses WiX and requires the Windows VBScript optional feature. Windows needs the Microsoft Edge WebView2 Runtime. For an offline installation, arrange the Evergreen Standalone Installer for x64 in advance if the laptop lacks WebView2. The MSI uses the system runtime and can download it when online.

From this directory:

```powershell
npm ci
npm run tauri -- build --ci --no-sign --target x86_64-pc-windows-msvc --bundles msi -- --locked
```

The MSI is in the workspace's `target/x86_64-pc-windows-msvc/release/bundle/msi/` directory. The Desktop Windows candidate workflow uploads the unsigned MSI and its SHA-256 checksum for internal validation.

To build the opt-in preview executable for a disposable Windows account, prepare the task described in the [recovery lab guide](../docs/recovery-beta.md) and run from this directory:

```powershell
npm run tauri -- build --ci --no-bundle --target x86_64-pc-windows-msvc --features recovery-lab -- --locked
```

Open **Startup & Background** in this build. Cancel a disable confirmation and check that the task stays enabled. Confirm a new disable, reopen the app, and confirm **Undo disable**. Check that Windows reports the restored flag and original task definition.

## Build the Linux RPM and DEB

The Linux candidate workflow uses Ubuntu 22.04 x64 as its build baseline. This covers the library baseline for Zorin OS 17 as well as the newer Zorin OS 18 base. The packages use GTK 3 and WebKitGTK 4.1, the XDG file picker portal, and Zenity for native action confirmations. The desktop package and executable are named `unfalter-desktop` so they can coexist with the `unfalter` CLI. The workflow checks both package launchers, opens the installed DEB under Ubuntu 22.04 as a standard user, and installs, opens, and uninstalls the RPM in a Fedora 45 container. Both launches use a virtual display. Fedora and Zorin hardware and desktop-session checks are separate.

Use the commands below on an Ubuntu 22.04 x64 build host with Node 24.11.0 and Rustup installed.

```sh
sudo apt-get update
sudo apt-get install --no-install-recommends build-essential ca-certificates curl file git \
  libayatana-appindicator3-dev librsvg2-dev libssl-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config rpm
npm ci
npm run tauri -- build --ci --no-sign --target x86_64-unknown-linux-gnu --bundles deb rpm -- --locked
```

The bundles are in the workspace's `target/x86_64-unknown-linux-gnu/release/bundle/` directory. The Desktop Linux candidate workflow uploads both unsigned packages and `SHA256SUMS`. Use the extracted artifact directory to verify the checksums and install the package for your distribution.

```sh
sha256sum --check SHA256SUMS
sudo dnf install ./unfalter-desktop-0.3.8-1.x86_64.rpm  # Fedora
sudo apt install ./unfalter-desktop_0.3.8_amd64.deb     # Zorin OS
```

Run the packaged workflow from the application menu, with Fedora first and Zorin OS second. `sudo dnf remove unfalter-desktop` or `sudo apt remove unfalter-desktop` removes the corresponding desktop package. The CLI has a separate package name.

## Regenerate the desktop contracts

When Rust diagnostic types change, regenerate the checked-in TypeScript contracts. From the workspace root in PowerShell:

```powershell
$bindings = cargo run --locked --quiet -p unfalter-cli --features desktop-contracts --example export_desktop_contracts
if ($LASTEXITCODE -ne 0) { throw 'Could not generate desktop contracts.' }
[IO.File]::WriteAllText((Join-Path $PWD 'desktop/src/contracts.ts'), ($bindings -join "`n") + "`n")
```

## Validate the installer

1. Verify the MSI checksum, install it, and open Unfalter as a standard user.
2. Verify that Overview refreshes when opened. Follow Storage, Battery, and Performance cards and check their readings. Compare system volume and battery capacity health with `unfalter check --json`. Where available, compare the drive counters and charging state with system diagnostics. Start and stop the live memory chart.
3. Refresh, export the HTML report, and check that the timestamp and measurements match the displayed scan. Open it while offline. Cancel a second save, then try the same filename and verify the original stays intact.
4. Close Unfalter and verify its desktop process exits. Uninstall it and verify the application menu entry is removed.
5. On the lower-spec laptop, record cold startup time, scan time, idle RAM including its WebView2 processes, and any visible stalls.

For the action controls, open **Storage → Free up storage**, scan, choose one category, and cancel the first confirmation. Reopen the confirmation when ready to clean it and check the result. In **Processes**, use the **Can end** filter with a supported app open. Save the app's work, choose **End process**, and verify the selected PID after refreshing the list.

The desktop and CLI share a source workspace and ship as separate packages.
