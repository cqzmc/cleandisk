# CleanDisk

[English](README.en.md) · [下载](https://github.com/cqzmc/cleandisk/releases) · [隐私与数据](docs/PRIVACY.md) · [安全报告](SECURITY.md) · [贡献指南](CONTRIBUTING.md)

CleanDisk 是一款开源的 Windows 磁盘分析与维护工具。查看文件和目录把空间用在了哪里，核对清理候选，再决定隔离、迁移或保留。

扫描、预览、保留、恢复和定时维护均可免费使用，核心功能无需账号或联网。可选 AI 服务可能按服务商的规则计费。

![CleanDisk 磁盘分析预览。界面使用示例数据，展示磁盘容量、目录占比和空间分布。](docs/assets/cleandisk-release.webp)

## 下载与使用

- **安装版**适用于 Windows x64。运行 GitHub Releases 中的 `CleanDisk_<版本>_x64-setup.exe`，安装器采用高 DPI 清晰渲染，会在需要时引导安装 Microsoft Edge WebView2。
- **便携版**解压到具有写入权限的目录后运行 `CleanDisk.exe`。应用需要 WebView2。保留同目录的 `portable.flag`，扫描快照和恢复记录保存在 `data/`。移动便携目录时一起保留这些文件。
- **校验**下载同一版本的 `SHA256SUMS.txt`，通过 PowerShell 的 `Get-FileHash -Algorithm SHA256 <文件名>` 比对。安装版和便携版均附带命令行工具。

## 主要功能

- **智能清理与全盘扫描**：内置系统缓存、开发工具链（Rust/Cargo、Node/pnpm/Bun、Python `venv`、Gradle/NuGet/Go、Git worktree、临时测试与大安装包等）及自定义路径环境变量缓存识别；默认智能分级为「建议处理 / 需你确认 / 专项只读」，并支持毫秒级取消扫描。
- **六道安全门禁与多种清理去向**：支持「系统回收站 / 同盘隔离区 / 跨盘隔离区 / 永久性删除」四种清理方式；执行前统一强制校验 Plan 签名、互斥锁、L0 系统与安全软件防勒索诱饵保护、目录联接图（`ReparseGraph`）、Restart Manager 文件占用与预检指纹，并在清理后自动校验 Electron 应用完整性。
- **虚拟磁盘（.vhdx）清理与压缩**：自动识别系统盘与自定义迁移盘上的 WSL2 / Docker `.vhdx` 虚拟磁盘，支持在应用内浏览并安全清理 WSL 系统缓存、容器镜像与用户确认目录，随后自动执行 `fstrim` 并只读压缩真正收缩宿主机体积。
- **空间分析与重复文件**：查看目录占用、空间分布、大文件与跨快照增长变化；重复文件按内容精确校验，支持同盘 NTFS 硬链接合并或安全清理，每组始终保留至少一份原件。
- **目录迁移与恢复中心**：支持将大型应用/数据目录复制校验后通过 NTFS 目录联接迁移至数据盘；隔离区与回收站记录统一在恢复中心管理与一键还原。
- **手机存储、定时检查与可选 AI 分析**：支持移动设备存储清理与备份、电源空闲只读定时巡检、硬件/进程/启动项信息查看，以及仅发送脱敏摘要的可选 AI 分析。

## 从源码构建

项目使用 Rust、Tauri 和 Vue。在 Windows x64 环境准备 Rust MSVC 工具链、Visual Studio C++ 生成工具、Node.js 24、pnpm 和 WebView2。

```powershell
pnpm install --frozen-lockfile
pnpm dev
```

构建安装包、便携包和校验文件可运行 `pwsh -File scripts/package-windows.ps1`。

普通问题请提交到 [GitHub Issues](https://github.com/cqzmc/cleandisk/issues)。涉及误删、数据丢失或安全的问题，请使用[私密报告渠道](SECURITY.md)。

本项目使用 [MIT 许可证](LICENSE)。
