# Unfalter desktop

Unfalter Desktop runs Machine Check and shows the storage and battery readings, evidence coverage, and findings from the shared Rust engine. Save HTML report exports the displayed scan to the file you select. It preserves any existing destination file. The app works offline once installed and runs as a standard user.

## Build the Windows MSI

Use Node 24.11.0, the workspace Rust toolchain, and a Visual Studio x64 developer shell with the desktop C++ tools. MSI bundling uses WiX and requires the Windows VBScript optional feature. Windows needs the Microsoft Edge WebView2 Runtime. For an offline installation, arrange the Evergreen Standalone Installer for x64 in advance if the laptop lacks WebView2. The MSI uses the system runtime and can download it when online.

From this directory:

```powershell
npm ci
npm run tauri -- build --ci --no-sign --target x86_64-pc-windows-msvc --bundles msi -- --locked
```

The MSI is in the workspace's `target/x86_64-pc-windows-msvc/release/bundle/msi/` directory. The Desktop Windows candidate workflow uploads the unsigned MSI and its SHA-256 checksum for internal validation.

## Build the Linux RPM and DEB

The Linux candidate workflow uses Ubuntu 22.04 x64 as its build baseline. This covers the library baseline for Zorin OS 17 as well as the newer Zorin OS 18 base. The packages use the installed GTK 3 and WebKitGTK 4.1 and the desktop's XDG file picker portal. The desktop package and executable are named `unfalter-desktop` so they can coexist with the `unfalter` CLI.

With Node 24.11.0 and Rustup installed, run from this directory on an Ubuntu 22.04 x64 build host:

```sh
sudo apt-get update
sudo apt-get install --no-install-recommends build-essential ca-certificates curl file git \
  libayatana-appindicator3-dev librsvg2-dev libssl-dev libwebkit2gtk-4.1-dev libxdo-dev pkg-config rpm
npm ci
npm run tauri -- build --ci --no-sign --target x86_64-unknown-linux-gnu --bundles deb rpm -- --locked
```

The bundles are in the workspace's `target/x86_64-unknown-linux-gnu/release/bundle/` directory. The Desktop Linux candidate workflow uploads both unsigned packages and `SHA256SUMS`. From the extracted artifact directory, verify the checksum and install the package for your distribution:

```sh
sha256sum --check SHA256SUMS
sudo dnf install ./unfalter-desktop-0.1.0-1.x86_64.rpm  # Fedora
sudo apt install ./unfalter-desktop_0.1.0_amd64.deb     # Zorin OS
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
2. Run Machine Check. Compare storage and battery coverage and readings with `unfalter check --json` from the CLI. Free space can change between samples.
3. Run again, save the HTML report to a user folder, and verify the report shows that scan's timestamp and findings. Open it while offline. Cancel a second save, then try the same filename and verify the original stays intact.
4. Close Unfalter and verify its desktop process exits. Uninstall it and verify the application menu entry is removed.
5. On the lower-spec laptop, record cold startup time, scan time, idle RAM including its WebView2 processes, and any visible stalls.

The desktop and CLI share a source workspace and ship as separate packages.
