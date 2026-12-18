<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/cleandisk-logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/cleandisk-logo.png">
    <img src="docs/assets/cleandisk-logo.png" alt="CleanDisk" width="320">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/releases/latest">
    <img src="https://img.shields.io/github/v/release/cqzmc/cleandisk?label=release&color=21684E" alt="Latest release" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/license-MIT-21684E" alt="MIT license" />
  </a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-172721" alt="Windows x64" />
  <a href="https://github.com/cqzmc/cleandisk">
    <img src="https://img.shields.io/github/stars/cqzmc/cleandisk?style=social" alt="Stars" />
  </a>
</p>

<p align="center">
  <b>See clearly, then clean. Open-source disk analysis &amp; cleanup for Windows.</b>
</p>

<p align="center">
  <img src="docs/assets/cleandisk-hero-en.png" alt="CleanDisk disk analysis: drive capacity, folder share and the space map with sample data" width="880" />
</p>

**See clearly, then clean.** Locate what consumes space, review cleanup candidates, then quarantine, relocate or keep. Scanning, preview, recovery and scheduled audits are free and work offline without an account; optional AI services may charge under their own pricing.

## Capabilities

<table>
<tr>
<td width="50%" valign="top"><b>Space analysis</b><br>Folder usage, space maps, large files and snapshot diffs; duplicate detection is content-verified and can merge via NTFS hardlinks while keeping one copy per group.</td>
<td width="50%" valign="top"><b>Rule-based cleanup</b><br>Rule packs for system caches and developer toolchains (Rust/Cargo, Node/pnpm/Bun, Python venv, Gradle/NuGet/Go, Git worktrees), tiered as suggested / needs confirmation / read-only.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Safety gates</b><br>ApprovalHash plan signature, mutation lock, L0 and EDR decoy protection, ReparseGraph junction checks, Restart Manager lock detection, preflight fingerprints; Electron app integrity verified after cleanup.</td>
<td width="50%" valign="top"><b>Quarantine &amp; restore</b><br>Recycle Bin / same-drive vault / cross-drive vault / permanent delete; everything quarantined is managed and restored from the Recovery Center.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Folder relocation</b><br>Verified copy plus an NTFS junction moves large folders to a data volume while the original path keeps working.</td>
<td width="50%" valign="top"><b>Virtual disks</b><br>Detects and cleans WSL2 and Docker <code>.vhdx</code> disks, then runs <code>fstrim</code> and a read-only compaction to reclaim real host space.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>App uninstall</b><br>Locates the install path and footprint, removes leftovers and re-checks afterwards.</td>
<td width="50%" valign="top"><b>Scheduled audits &amp; AI</b><br>Read-only idle audits plus hardware and startup diagnostics; optional AI sends anonymized summaries only, with the key encrypted by DPAPI.</td>
</tr>
</table>

## Downloads

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/releases/latest/download/CleanDisk-windows-x64-setup.exe">
    <img src="https://img.shields.io/badge/%E2%AC%93%20Download%20CleanDisk%20for%20Windows-21684E?style=for-the-badge&logo=windows&logoColor=white" alt="Download the Windows installer" />
  </a>
</p>

**Windows x64** · HiDPI NSIS setup that fetches Microsoft Edge WebView2 if required. Verify with the release's `SHA256SUMS.txt` (`Get-FileHash -Algorithm SHA256 <file>`); portable build, release notes and past versions: [GitHub Releases](https://github.com/cqzmc/cleandisk/releases).

## Quick start

1. Run the installer and pick an install directory.
2. Select a drive or folder → scan, cancellable at any time.
3. Review candidates and destinations → execute; quarantined items can be restored from the Recovery Center.

## Command line

Both distributions ship `cleandisk-cli.exe`; add `--json` for script- and agent-friendly output.

```powershell
cleandisk-cli.exe plan C: --full --out plan.json
cleandisk-cli.exe execute --plan plan.json --approve <ApprovalHash>
cleandisk-cli.exe --json verify-apps
```

## Build from source

Rust + Tauri + Vue. On Windows x64 prepare the Rust MSVC toolchain, VS C++ build tools, Node.js 24, pnpm and WebView2.

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/actions/workflows/ci.yml">
    <img src="https://github.com/cqzmc/cleandisk/actions/workflows/ci.yml/badge.svg" alt="CI status" />
  </a>
</p>

```powershell
pnpm install --frozen-lockfile
pnpm dev
pwsh -File scripts/package-windows.ps1
```

## License

CleanDisk is open source under the [MIT license](LICENSE): commercial use, modification and redistribution are allowed as long as the copyright and license notice are kept. The software is provided "as is", without warranty of any kind.
