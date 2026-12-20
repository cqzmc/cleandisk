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

**See clearly, then clean.** Locate what consumes space, preview and review cleanup candidates, then quarantine, relocate or keep. Scanning, local preview, recovery and scheduled audits are free and work offline without an account; optional AI services may charge under their own pricing.

## Capabilities

<table>
<tr>
<td width="50%" valign="top"><b>Space analysis &amp; local preview</b><br>Folder usage, space maps, large files and same-scope snapshot / ~7-day diffs (with unreadable and unlisted deltas separated); duplicate detection supports read-only compare folders, always-keep protection, content verification and NTFS hardlink merging (keeping at least one copy per group); shared local read-only preview (PNG/JPEG/WebP, PDF first page, XLSX first-sheet values and side-by-side compare) across duplicates, large files and Recovery Center.</td>
<td width="50%" valign="top"><b>Smart &amp; rule-based cleanup</b><br>Quick check on the home view plus targeted post-cleanup re-checks for affected rules; rule packs for system caches, desktop apps and developer toolchains (Rust/Cargo, Node/pnpm/Bun, Python venv, Gradle/NuGet/Go, Git worktrees), tiered as suggested / needs confirmation / read-only, with IM attachments unchecked by default and previously restored paths deprioritized locally.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Safety gates &amp; real accounting</b><br>Preflight checks (including CLI <code>--dry-run</code> / <code>--preflight-token</code> 10-minute window) and post-confirmation handle-level re-verification, paired with ApprovalHash plan signatures, mutation lock, L0/EDR decoy and ReparseGraph junction checks, and Restart Manager lock detection; receipts separate estimated size, processed size, NTFS allocation/hardlinks and actual per-drive free-space change; Electron app integrity verified after cleanup.</td>
<td width="50%" valign="top"><b>Quarantine &amp; Recovery Center</b><br>Recycle Bin / same-drive vault / cross-drive vault / permanent delete (with synced cross-volume verification and dual Recycle Bin index/payload checks); Recovery Center manages batches with search, read-only preview, same-name preservation, save-as restore, recovery index rebuild and interrupted-move verification.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Folder relocation</b><br>Verified copy plus an NTFS junction moves large folders to a data volume while the original path keeps working.</td>
<td width="50%" valign="top"><b>Virtual disks</b><br>Detects and cleans WSL2 and Docker <code>.vhdx</code> disks, then runs <code>fstrim</code> and a read-only compaction to reclaim real host space.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>App uninstall</b><br>Locates the install path and footprint, removes leftovers and re-checks afterwards.</td>
<td width="50%" valign="top"><b>Phone storage</b><br>Connects over Windows WPD/MTP for read-only storage analysis, screening large videos, duplicates, similar and low-quality photos, with verified export to PC before freeing space.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>System diagnostics &amp; audits</b><br>Read-only idle scheduled audits, hardware configuration &amp; live metrics, plus process and startup diagnostics.</td>
<td width="50%" valign="top"><b>Optional AI assistant</b><br>Per-candidate cleanup impact assessment and contextual Q&amp;A; sends anonymized summaries and metadata only, with the API key encrypted locally via Windows DPAPI.</td>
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

1. Run the installer and pick an install directory (in-app download, SHA-256 verification and one-click updates supported since `v0.1.5`).
2. Select a drive or folder → quick check or space scan, cancellable at any time.
3. Preview and review candidates and destinations → confirm after preflight to execute; quarantined items can be searched, previewed and restored from the Recovery Center.

## Command line

Both distributions ship `cleandisk-cli.exe`; add `--json` for script- and agent-friendly output.

Preview the paths and destination first. After confirmation, use the same plan and options within 10 minutes. Replace the example hash and token. Preview again if the scope changes or the token expires.

```powershell
cleandisk-cli.exe plan C: --full --out plan.json
cleandisk-cli.exe --json execute --plan plan.json --approve <ApprovalHash> --dry-run
cleandisk-cli.exe execute --plan plan.json --approve <ApprovalHash> --preflight-token <preflight_token>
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
