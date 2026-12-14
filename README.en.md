# CleanDisk

[简体中文](README.md) · [Downloads](https://github.com/cqzmc/cleandisk/releases) · [Privacy](docs/PRIVACY.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

CleanDisk is an open-source disk analysis and maintenance tool for Windows. See which files and folders use space, review cleanup candidates, and decide what to quarantine, relocate, or keep.

Scanning, preview, exclusions, recovery, and scheduled maintenance are free. Core features work offline without an account. Optional AI services may charge under their own pricing.

![CleanDisk disk analysis showing drive capacity, folders and a space map with sample data.](docs/assets/cleandisk-release.webp)

## Downloads

- **Installer**. Run `CleanDisk_<version>_x64-setup.exe` on Windows x64. HiDPI NSIS setup fetches Microsoft Edge WebView2 if required.
- **Portable**. Extract the ZIP to a writable directory and launch `CleanDisk.exe` with WebView2 installed. Keep `portable.flag` beside the executable to store scan snapshots and recovery records in the adjacent `data/` directory. Preserve both when moving a portable installation.
- **Verification**. Use PowerShell's `Get-FileHash -Algorithm SHA256 <file>` and compare it with `SHA256SUMS.txt` from the same release. Both distributions include the command-line tool. [GitHub Releases](https://github.com/cqzmc/cleandisk/releases)

## Features

- **Smart cleanup & deep scanning**: Covers system caches, developer toolchains (Rust/Cargo, Node/pnpm/Bun, Python `venv`, Gradle/NuGet/Go, Git worktrees, temp builds, and installers), and custom-path environment caches with clear risk tiers and instant scan cancellation.
- **Six-gate safety pipeline & flexible destinations**: Choose between Recycle Bin, Same-drive vault, Cross-drive vault, or Permanent delete (instant free space). Every execution still enforces plan signatures, mutation locks, L0 system & EDR decoy protection, `ReparseGraph` junction guards, Restart Manager lock detection, preflight fingerprints, and post-flight Electron app integrity verification.
- **Virtual disk (`.vhdx`) cleanup & compaction**: Detects WSL2 and Docker `.vhdx` disks across default and relocated drives, lets you inspect and safely clean WSL caches, unused container images, or confirmed user directories, runs `fstrim`, and compacts `.vhdx` read-only to reclaim real host disk space.
- **Disk analysis & duplicate files**: Inspect folder usage, space maps, large files, and snapshot diffs; deduplicate exact content matches via NTFS hardlinks or safe removal while always keeping at least one copy per group.
- **Folder relocation & Recovery Center**: Relocate large app or workspace folders to another fixed NTFS volume via verified copy + NTFS Junction, and restore quarantined or recycled items from Recovery Center.
- **Mobile storage, scheduled checks & optional AI analysis**: Manage mobile device storage and backups, schedule read-only idle checks, view hardware/process/startup diagnostics, and optionally analyze anonymized summaries via OpenAI-compatible HTTPS endpoints.

## Build from source

Use the Rust MSVC toolchain, Visual Studio C++ build tools, Node.js 24, pnpm, and WebView2 on Windows x64.

```powershell
pnpm install --frozen-lockfile
pnpm dev
```

Run `pwsh -File scripts/package-windows.ps1` to build the installer, portable ZIP, and checksums.

Report ordinary issues on [GitHub Issues](https://github.com/cqzmc/cleandisk/issues). For possible data loss or security issues, use the [private reporting process](SECURITY.md).

CleanDisk is licensed under the [MIT License](LICENSE).
