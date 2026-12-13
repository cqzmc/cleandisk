# CleanDisk

[English](README.en.md) · [下载](https://github.com/cqzmc/cleandisk/releases) · [隐私与数据](docs/PRIVACY.md) · [安全报告](SECURITY.md) · [贡献指南](CONTRIBUTING.md)

CleanDisk 是一款开源的 Windows 磁盘分析与维护工具。查看文件和目录把空间用在了哪里，核对清理候选，再决定隔离、迁移或保留。

扫描、预览、保留、恢复和定时维护均可免费使用，核心功能无需账号或联网。可选 AI 服务可能按服务商的规则计费。

![CleanDisk 磁盘分析预览。界面使用示例数据，展示磁盘容量、目录占比和空间分布。](docs/assets/cleandisk-release.webp)

## 演示视频

[![CleanDisk 宣传视频封面（1080p，56 秒）。点击下载或观看完整视频。](docs/assets/cleandisk-promo-poster.webp)](https://github.com/cqzmc/cleandisk/raw/main/docs/assets/CleanDisk-Promo-1080p.mp4)

点击封面获取 [CleanDisk-Promo-1080p.mp4](https://github.com/cqzmc/cleandisk/raw/main/docs/assets/CleanDisk-Promo-1080p.mp4)（1080p · 56 秒 · 20.2 MB，也可在[仓库文件页](docs/assets/CleanDisk-Promo-1080p.mp4)查看）。

## 下载与使用

- **安装版**适用于 Windows x64。运行 GitHub Releases 中的 `CleanDisk_<版本>_x64-setup.exe`，安装器会在需要时引导安装 Microsoft Edge WebView2。
- **便携版**解压到具有写入权限的目录后运行 `CleanDisk.exe`。应用需要 WebView2。保留同目录的 `portable.flag`，扫描快照和恢复记录保存在 `data/`。移动便携目录时一起保留这些文件。
- **校验**下载同一版本的 `SHA256SUMS.txt`，通过 PowerShell 的 `Get-FileHash -Algorithm SHA256 <文件名>` 比对。安装版和便携版均附带命令行工具。

## 主要功能

- **磁盘分析**查看目录占用、空间分布、大文件和快照变化。受限目录、云端占位和文件系统元数据可能让扫描汇总与卷容量统计有所差异。
- **规则清理**按风险查看候选路径和处理影响。执行前仍会检查保护路径、目录联接和应用占用。系统管理的存储提供 Windows 原生处理入口或操作指引。
- **重复文件**按内容匹配，每组至少保留一份。处理前可核对副本路径。
- **目录迁移**将支持的数据复制并校验到另一块固定 NTFS 卷。切换位置和清理原盘备份分别确认。
- **恢复中心**查看隔离与回收站记录。选择同盘隔离时，可在文件仍保留于隔离区期间还原。永久清空隔离区后才释放这部分同盘空间。
- **系统信息与 AI 分析**查看硬件、进程和启动项。AI 分析可选，发起请求后才向配置的模型服务发送经过处理的摘要。

## 从源码构建

项目使用 Rust、Tauri 和 Vue。在 Windows x64 环境准备 Rust MSVC 工具链、Visual Studio C++ 生成工具、Node.js 24、pnpm 和 WebView2。

```powershell
pnpm install --frozen-lockfile
pnpm dev
```

构建安装包、便携包和校验文件可运行 `pwsh -File scripts/package-windows.ps1`。

普通问题请提交到 [GitHub Issues](https://github.com/cqzmc/cleandisk/issues)。涉及误删、数据丢失或安全的问题，请使用[私密报告渠道](SECURITY.md)。

本项目使用 [MIT 许可证](LICENSE)。
