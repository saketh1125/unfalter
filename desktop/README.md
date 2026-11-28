# Unfalter desktop

The Windows x64 candidate runs Machine Check and shows the storage and battery readings, evidence coverage, and findings from the shared Rust engine. Save HTML report exports the displayed scan to the file you select. It preserves any existing destination file. The app works offline once installed and runs as a standard user.

## Build the Windows MSI

Use Node 24.11.0, the workspace Rust toolchain, and a Visual Studio x64 developer shell with the desktop C++ tools. MSI bundling uses WiX and requires the Windows VBScript optional feature. Windows needs the Microsoft Edge WebView2 Runtime. For an offline installation, arrange the Evergreen Standalone Installer for x64 in advance if the laptop lacks WebView2. The MSI uses the system runtime and can download it when online.

From this directory:

```powershell
npm ci
npm run tauri -- build --ci --no-sign --target x86_64-pc-windows-msvc --bundles msi -- --locked
```

The MSI is in the workspace's `target/x86_64-pc-windows-msvc/release/bundle/msi/` directory. The Desktop Windows candidate workflow uploads the unsigned MSI and its SHA-256 checksum for internal validation.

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
4. Close Unfalter and verify its desktop process exits. Uninstall it and verify the Start menu entry is removed.
5. On the lower-spec laptop, record cold startup time, scan time, idle RAM including its WebView2 processes, and any visible stalls.

Linux desktop packages and their platform validation follow the Windows candidate. The desktop and CLI share a source workspace and ship as separate packages.
