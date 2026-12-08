# CleanDisk

[English](README.md) · [隐私与数据](docs/PRIVACY.md) · [安全报告](SECURITY.md) · [贡献指南](CONTRIBUTING.md)

CleanDisk 是一个用 Rust、Tauri 和 Vue 构建的 Windows 磁盘分析与维护工具，用于查看空间占用、核对清理候选、查找重复文件和迁移目录。

仓库目前提供项目文档，源代码和 Windows 安装包正在做首发准备。发布后可在 [GitHub Releases](https://github.com/cqzmc/cleandisk/releases) 查看发行说明、下载文件和校验值。

## 功能

- **磁盘分析**按卷或目录扫描，显示逻辑大小、估算实占和快照变化。访问权限、文件系统元数据等因素会使实扫总量与卷已用空间存在差异。
- **规则清理**展示候选项的风险和处理影响。扫描和清理是两项操作。执行前请核对待处理内容，需要保留还原能力时请选择文件隔离。
- **重复文件**按内容查重，每组至少留一份。勾选前请确认软件仍在使用哪些路径。
- **空间搬家**将目录复制并校验到另一块固定 NTFS 卷。切换位置和删除原盘备份分别确认，保留备份期间可还原。
- **系统信息**展示硬件、进程与启动项。可选的 AI 辅助评估在用户发起请求后，向所选服务发送有限目录元数据。[查看数据范围](docs/PRIVACY.md)

## 反馈

普通问题和建议请提交到 [GitHub Issues](https://github.com/cqzmc/cleandisk/issues)。可能导致误删、数据丢失或绕过保护的问题，请通过[安全报告渠道](SECURITY.md)提交。

本项目使用 [MIT 许可证](LICENSE)。
