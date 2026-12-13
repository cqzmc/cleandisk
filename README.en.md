# CleanDisk

[简体中文](README.md) · [Downloads](https://github.com/cqzmc/cleandisk/releases) · [Privacy](docs/PRIVACY.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

CleanDisk is an open-source disk analysis and maintenance tool for Windows. See which files and folders use space, review cleanup candidates, and decide what to quarantine, relocate, or keep.

Scanning, preview, exclusions, recovery, and scheduled maintenance are free. Core features work offline without an account. Optional AI services may charge under their own pricing.

![CleanDisk disk analysis showing drive capacity, folders and a space map with sample data.](docs/assets/cleandisk-release.webp)

## Promo Video

[![CleanDisk promo video cover (1080p, 56 seconds, narrated in Chinese). Click to download or watch the full video.](docs/assets/cleandisk-promo-poster.webp)](https://github.com/cqzmc/cleandisk/raw/main/docs/assets/CleanDisk-Promo-1080p.mp4)

Click the cover to get [CleanDisk-Promo-1080p.mp4](https://github.com/cqzmc/cleandisk/raw/main/docs/assets/CleanDisk-Promo-1080p.mp4) (1080p · 56s · 20.2 MB, narrated in Chinese; also available on the [repository file page](docs/assets/CleanDisk-Promo-1080p.mp4)).

## Downloads

- **Installer**. Run `CleanDisk_<version>_x64-setup.exe` on Windows x64. Setup fetches Microsoft Edge WebView2 if required.
- **Portable**. Extract the ZIP to a writable directory and launch `CleanDisk.exe` with WebView2 installed. Keep `portable.flag` beside the executable to store scan snapshots and recovery records in the adjacent `data/` directory. Preserve both when moving a portable installation.
- **Verification**. Use PowerShell's `Get-FileHash -Algorithm SHA256 <file>` and compare it with `SHA256SUMS.txt` from the same release. Both distributions include the command-line tool. [GitHub Releases](https://github.com/cqzmc/cleandisk/releases)

## Features

- **Disk analysis** shows folder usage, a space map, large files, and changes between scans. Restricted directories, cloud placeholders, and filesystem metadata can account for differences from volume totals.
- **Rule-based cleanup** shows candidate paths and their expected impact. Execution rechecks protected locations, directory links, and application usage. Windows-managed storage uses a supported Windows workflow or provides guidance.
- **Duplicate files** are matched by content. Review the paths and keep at least one copy per group.
- **Folder relocation** copies and verifies supported data on another fixed NTFS volume. Switching paths and clearing the original copy require separate confirmation.
- **Recovery Center** shows quarantine and Recycle Bin records. Same-volume quarantine is reversible while the items remain in the vault and frees that space when the vault is purged.
- **System information and optional AI analysis** cover hardware, processes, and startup items. The AI service receives a processed summary after you request an analysis.

## Build from source

Use the Rust MSVC toolchain, Visual Studio C++ build tools, Node.js 24, pnpm, and WebView2 on Windows x64.

```powershell
pnpm install --frozen-lockfile
pnpm dev
```

Run `pwsh -File scripts/package-windows.ps1` to build the installer, portable ZIP, and checksums.

Report ordinary issues on [GitHub Issues](https://github.com/cqzmc/cleandisk/issues). For possible data loss or security issues, use the [private reporting process](SECURITY.md).

CleanDisk is licensed under the [MIT License](LICENSE).
