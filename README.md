# CleanDisk

[简体中文](README.zh-CN.md) · [Privacy](docs/PRIVACY.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

CleanDisk is a Windows disk analysis and maintenance tool built with Rust, Tauri and Vue. It helps you see where space went, review cleanup candidates and decide what to do with the files.

The repository currently contains the project documentation. Source code and Windows packages are being prepared for the first public release. Published packages, release notes and checksums will be available under [GitHub Releases](https://github.com/cqzmc/cleandisk/releases).

## What CleanDisk does

- **Disk analysis** inventories selected volumes and folders, compares logical size with estimated disk usage, and uses saved snapshots to show changes over time. Access restrictions and filesystem metadata can leave a gap between the scan and the volume totals.
- **Rule-based cleanup** describes each candidate's risk and expected impact. A routine cleanup and a disk scan are separate actions. Review the proposed files before confirming and use the quarantine workflow when you need a way to restore them.
- **Duplicate files** compares file contents. Keep at least one copy in every group and review which paths applications still use.
- **Folder relocation** copies and verifies a folder on another fixed NTFS volume. Switching to the new location and removing the source backup require separate confirmation.
- **System information** shows hardware, processes and startup entries. The optional AI review sends limited folder metadata to the selected provider after you request a review. [Privacy details](docs/PRIVACY.md)

## Get help

Use [GitHub Issues](https://github.com/cqzmc/cleandisk/issues) for ordinary bugs and ideas. Report possible data loss, unsafe cleanup rules and security issues through the [private reporting process](SECURITY.md).

CleanDisk is licensed under the [MIT License](LICENSE).
