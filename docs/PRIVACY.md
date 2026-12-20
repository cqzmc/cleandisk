# Privacy and data / 隐私与数据

This document describes the data handled by CleanDisk. Check the release notes for version-specific changes.

本文说明 CleanDisk 处理的数据。各版本的差异请查看发行说明。

## Local data / 本地数据

- Scans process file metadata such as paths, sizes, attributes and timestamps. Duplicate detection also reads the contents of eligible files to compare their hashes. System and diagnostic views may include device information, executable paths, startup commands or account information.
- Scan snapshots, quarantine history and relocation records use a local SQLite database. By default it is at `%LOCALAPPDATA%\CleanDisk\state.db`. With `portable.flag` next to the executable, the database is under `data\state.db` next to it. Quarantined files are stored in the selected volume's `.CleanDiskVault` directory when using the vault workflow.
- 磁盘扫描在本机读取路径、大小、时间和属性等元数据。查重会读取符合条件的文件内容以比较哈希。系统视图和诊断报告可能包含设备资料、可执行文件路径、启动命令或账号信息。
- 快照、隔离记录和迁移记录保存在本地数据库。默认位置为 `%LOCALAPPDATA%\CleanDisk\state.db`。启用 `portable.flag` 时，数据库位于程序同目录的 `data\state.db`。选择隔离方式执行清理时，文件移入对应卷的 `.CleanDiskVault`。
- Always Keep paths, scheduled-check summaries and pause settings also stay in the local database. Duplicate scans may reuse recent file hashes in memory until the app exits. File operations still recheck the contents of selected duplicates.
- “始终保留”路径、定时检查摘要和暂停设置也保存在本地数据库。查重在应用运行期间可以复用最近的文件哈希。实际处理前仍会核对所选重复文件的内容。
- The `vault-recovery` directory beside the database holds recovery manifests for completed quarantine batches. They contain original paths, vault paths, and metadata used to verify archived items. Preserve this directory with the database when moving a portable installation.
- 主库旁的 `vault-recovery` 目录保存已完成隔离批次的恢复清单，其中包含原路径、隔离路径及核对隔离副本所需的元数据。迁移便携版时，请将该目录和数据库一并保留。
- 在磁盘分析的变化页清除历史，会清除所有盘的扫描快照和对比结果。目录联接保护信息、保留设置、隔离文件和恢复记录仍会保留。智能清理在本地读取恢复记录，避免再次预选曾还原或近期反复隔离的路径。
- 仅比对目录会参与本地内容查重。始终保留的路径排除在查重范围外。预览只在主动打开时读取本地图片、PDF 首页或 XLSX 原始单元格值，不上传文件正文，不执行宏，也不重新计算公式。手动选择对比文件不会将它加入清理清单。预览内容不会写入扫描历史。
- Space details read desktop app names, estimated sizes and available install paths from local Windows uninstall entries. Custom cache discovery reads selected path settings from local browser and package-manager configuration. Docker usage queries the local Docker Desktop Linux engine only when requested. These details stay on the device.
- 空间明细读取 Windows 本地卸载记录中的桌面应用名称、登记大小与可核实的安装位置。自定义缓存识别只提取本机浏览器和包管理器配置中的指定路径设置。Docker 占用按需查询本机 Docker Desktop Linux 引擎。这些数据留在本机。

- Android USB scan results, displayed thumbnails, and audio played in the app are held in memory. The local `android-samples-v1.json` and `android-image-cache-v1.json` caches store only anonymized hashes/visual signatures (no paths or filenames) to speed up repeat duplicate, similar-photo, and quality scans. The local `android-history-v1.json` stores only hashed device storage IDs, totals, and standard root folder byte counts (custom folder names are aggregated anonymously) to show growth since the previous scan. Extracted video thumbnails are cached locally under `android-thumb-cache-v1/` using opaque BLAKE3 hash filenames (no device paths or filenames, bounded in count and size) so list thumbnails load immediately on revisit. Windows thumbnail generation for videos and opening media with another app use the local `android-preview` folder. Backup cleanup stores verified copies under `android-backups`; structured PC export copies selected files into the local folder you choose.
- Android USB 扫描结果、显示的缩略图和应用内播放的音频保存在内存中。本地 `android-samples-v1.json` 与 `android-image-cache-v1.json` 只保存不含路径与文件名的匿名指纹和视觉特征，用于加速后续查重、相似照片与低质照片检测；`android-history-v1.json` 只按哈希存储标识记录总占用及标准目录字节数（自定义目录名匿名聚合），用于展示较上次扫描的变化；视频缩略图按匿名 BLAKE3 哈希文件名缓存在本地 `android-thumb-cache-v1/`（不含设备路径与文件名，并限制数量与总容量），便于重复浏览时直接展示。部分视频生成缩略图或用外部应用打开媒体时，会使用本地 `android-preview` 目录。备份清理保存在 `android-backups`；「导出」按原目录结构复制到指定本地文件夹。

## Optional AI requests / 可选的 AI 请求

When you explicitly fetch or test models, or submit a folder review, CleanDisk connects to the HTTPS endpoint you configured and authenticates with the key you entered. For folder reviews it sends the selected model, response language, and per-item index, inferred category, rounded size in MiB, file count and an AppData flag. Those requests exclude full paths, file names and file contents. The endpoint and model are stored in app preferences. The API key is encrypted with Windows DPAPI (current Windows user scope) and stored beside `state.db` in `ai-key.dpapi` so it persists across restarts and updates without writing plaintext; clearing the field deletes the file. The provider's own data policies govern requests it receives.

主动获取或测试模型、发起目录评估时，CleanDisk 会连接你配置的 HTTPS 服务，并用你输入的密钥认证。目录评估会发送模型、回复语言，以及每条记录的编号、推测类型、取整后的 MiB 大小、文件数和 AppData 标记。请求不含完整路径、文件名或文件内容。服务地址和模型保留在应用偏好中，API Key 使用 Windows DPAPI（仅当前本机用户可解密）加密保存在 `state.db` 同目录的 `ai-key.dpapi` 中，重启与升级后自动保留且不落明文，清空输入框即删除密文文件。服务方收到请求后的处理方式以其政策为准。

Workspace analysis sends a processed summary of the selected workspace and your question. Enter questions without private data. Automatic retries can resend the same processed request to the selected provider.

工作区 AI 分析发送经过处理的工作区摘要和你输入的问题。请避免在问题中填写隐私资料。模型截断时，自动重试可能将同一份处理后的请求再次发送给所选服务。

## Update checks / 更新检查

Update checks look up public release metadata on GitHub and compare versions locally. When you start an update in-app, CleanDisk downloads the matching official installer or portable archive via GitHub's release endpoint, verifies its SHA-256 checksum against the same release's `SHA256SUMS.txt` when available, and launches the verified package. You can turn off automatic checks in Settings.

更新检查从 GitHub 查询公开的发行信息并在本机比较版本。用户主动点击更新时，应用会从官方 Release 接口下载对应安装包或便携包，对照同版 `SHA256SUMS.txt` 完成 SHA-256 校验后拉起安装程序；可在「设置」关闭自动检查。

## Sharing details / 分享资料

Treat screenshots, exports, saved databases and quarantine files as sensitive. Before attaching an example to GitHub, remove account names, user names, device identifiers, personal or work paths, startup command arguments and credentials. Share a small synthetic example whenever possible.

截图、导出报告、快照数据库和隔离文件都有可能包含敏感信息。提交到 GitHub 前请去掉账号、用户名、设备标识、个人或企业路径、启动命令参数和凭证，优先分享最小的模拟样例。
