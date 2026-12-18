<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/cleandisk-logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/cleandisk-logo.png">
    <img src="docs/assets/cleandisk-logo.png" alt="CleanDisk" width="320">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/releases/latest">
    <img src="https://img.shields.io/github/v/release/cqzmc/cleandisk?label=release&color=21684E" alt="最新版本" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/license-MIT-21684E" alt="MIT 许可证" />
  </a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-172721" alt="Windows x64" />
  <a href="https://github.com/cqzmc/cleandisk">
    <img src="https://img.shields.io/github/stars/cqzmc/cleandisk?style=social" alt="Star 数" />
  </a>
</p>

<p align="center">
  <b>先看清，再清理。开源的 Windows 磁盘分析与清理工具。</b>
</p>

<p align="center">
  <img src="docs/assets/cleandisk-release.webp" alt="CleanDisk 磁盘分析主界面：磁盘容量、目录占比与空间分布（示例数据）" width="880" />
</p>

**先看清，再清理。** 定位占用、核对清理候选，再决定隔离、迁移还是保留。扫描、预览、恢复与定时巡检免费可用，核心功能离线免账号；可选 AI 按服务商规则计费。

## 能力

<table>
<tr>
<td width="50%" valign="top"><b>空间分析</b><br>目录占用、空间分布、大文件与快照增量对比；重复文件内容级校验，支持 NTFS 硬链接合并，每组保留至少一份原件。</td>
<td width="50%" valign="top"><b>规则化清理</b><br>系统缓存与开发工具链规则包（Rust/Cargo、Node/pnpm/Bun、Python venv、Gradle/NuGet/Go、Git worktree）；按「建议处理 / 需确认 / 只读」分级。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>安全门禁</b><br>ApprovalHash 计划签名、变更互斥锁、L0 与 EDR 诱饵保护、ReparseGraph 联接点校验、Restart Manager 占用检测、预检指纹；事后校验 Electron 应用完整性。</td>
<td width="50%" valign="top"><b>隔离与恢复</b><br>回收站 / 同盘隔离 / 跨盘隔离 / 永久删除四种去向；恢复中心统一管理与一键还原。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>目录迁移</b><br>校验复制后以 NTFS 联接点迁移至数据卷，源路径保持可用。</td>
<td width="50%" valign="top"><b>虚拟磁盘</b><br>WSL2 与 Docker <code>.vhdx</code> 识别与清理，<code>fstrim</code> 后只读压缩真实收缩宿主机体积。</td>
</tr>
<tr>
<td width="50%" valign="top"><b>应用卸载</b><br>定位安装位置、占用体积与残留目录，卸载后复查。</td>
<td width="50%" valign="top"><b>定时巡检与 AI</b><br>空闲只读巡检、硬件与启动项诊断；可选 AI 仅发送脱敏摘要，密钥经 DPAPI 加密。</td>
</tr>
</table>

## 下载

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/releases/latest/download/CleanDisk-windows-x64-setup.exe">
    <img src="https://img.shields.io/badge/%E2%AC%93%20Download%20CleanDisk%20for%20Windows-21684E?style=for-the-badge&logo=windows&logoColor=white" alt="下载 Windows 安装版" />
  </a>
</p>

**Windows x64** · NSIS 高 DPI 安装器，缺少 WebView2 时自动引导安装。校验用同版 `SHA256SUMS.txt`（`Get-FileHash -Algorithm SHA256 <file>`）；便携版、发行说明与历史版本见 [GitHub Releases](https://github.com/cqzmc/cleandisk/releases)。

## 快速上手

1. 运行安装器，选择安装目录。
2. 选中磁盘或目录 → 扫描，可随时取消。
3. 核对清理候选与去向 → 执行；隔离项可在恢复中心还原。

## 命令行

安装包内附 `cleandisk-cli.exe`，加 `--json` 输出便于脚本与 Agent 调用。

```powershell
cleandisk-cli.exe plan C: --full --out plan.json
cleandisk-cli.exe execute --plan plan.json --approve <ApprovalHash>
cleandisk-cli.exe --json verify-apps
```

## 从源码构建

Rust + Tauri + Vue。Windows x64 需要 Rust MSVC 工具链、VS C++ 生成工具、Node.js 24、pnpm 与 WebView2。

<p align="center">
  <a href="https://github.com/cqzmc/cleandisk/actions/workflows/ci.yml">
    <img src="https://github.com/cqzmc/cleandisk/actions/workflows/ci.yml/badge.svg" alt="CI 状态" />
  </a>
</p>

```powershell
pnpm install --frozen-lockfile
pnpm dev
pwsh -File scripts/package-windows.ps1
```

## 许可证

CleanDisk 以 [MIT 许可证](LICENSE) 开源：允许商业使用、修改与再分发，只需保留版权与许可声明；软件按「原样」提供，不附带担保。
