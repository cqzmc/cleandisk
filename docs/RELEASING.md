# First release checklist / 首次发布清单

Run `pwsh -File scripts/package-windows.ps1` from the repository on Windows x64 after installing the pinned frontend dependencies. The command builds the NSIS installer and the portable ZIP, collects third-party notices and writes `SHA256SUMS.txt` under `target/distribution/v<version>/`. GitHub's tag workflow calls the same script and verifies the tag against the application version.

在 Windows x64 仓库根目录安装锁定的前端依赖后，运行 `pwsh -File scripts/package-windows.ps1`。脚本生成安装包、便携包、第三方许可通知和 SHA-256 校验值。GitHub 标签工作流使用同一脚本，并核对标签与应用版本。

## Before publishing source / 源码公开前

- [ ] Freeze a reviewable source commit. Review the exact Git tree and the history that will reach GitHub. Scan for secrets and remove real machine paths, account data, logs, databases, diagnostic exports and workplace references from public examples.
- [ ] Verify permission to distribute bundled icons, screenshots, rule samples and any copied material. Generate dependency license notices for the actual files distributed in the package where applicable.
- [ ] Run CI from a clean Windows checkout. Select a supported Rust toolchain, pin the Node and pnpm versions used by CI, install the checked-in lockfile and pass formatting, lint, safety tests, type checking and builds.
- [ ] Keep public docs, code, rule schema and version numbers aligned. Record the tested Windows versions, filesystems, and administrator requirements.

## Before distributing Windows binaries / 发放 Windows 安装包前

- [ ] Run the packaged app on a clean Windows x64 system. Check C and data volumes, inaccessible folders, cloud placeholders and junctions. Verify preview, quarantine, restore, duplicate preservation and relocation recovery with synthetic files.
- [ ] Verify usage by a standard Windows account. Exercise process and startup controls with disposable third-party examples and confirm protected items stay read-only.
- [ ] Verify the installer and archive, including uninstall and the documented database location. A portable archive that promises local storage should contain `portable.flag`; check the extracted archive on a clean machine.
- [ ] Generate SHA-256 checksums, verify each published binary against them, and record binary signing status and any installation limitations in release notes.
- [ ] Review the tag-triggered release workflow and prepare release notes covering supported environments, limitations, data handling and restore instructions. Publish only the artifacts from the verified source commit.
