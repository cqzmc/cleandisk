# Privacy and data / 隐私与数据

This document describes the data handled by CleanDisk. Check the release notes for version-specific changes.

本文说明 CleanDisk 处理的数据。各版本的差异请查看发行说明。

## Local data / 本地数据

- Scans process file metadata such as paths, sizes, attributes and timestamps. Duplicate detection also reads the contents of eligible files to compare their hashes. System and diagnostic views may include device information, executable paths, startup commands or account information.
- Scan snapshots, quarantine history and relocation records use a local SQLite database. By default it is at `%LOCALAPPDATA%\CleanDisk\state.db`. With `portable.flag` next to the executable, the database is under `data\state.db` next to it. Quarantined files are stored in the selected volume's `.CleanDiskVault` directory when using the vault workflow.
- 磁盘扫描在本机读取路径、大小、时间和属性等元数据。查重会读取符合条件的文件内容以比较哈希。系统视图和诊断报告可能包含设备资料、可执行文件路径、启动命令或账号信息。
- 快照、隔离记录和迁移记录保存在本地数据库。默认位置为 `%LOCALAPPDATA%\CleanDisk\state.db`。启用 `portable.flag` 时，数据库位于程序同目录的 `data\state.db`。选择隔离方式执行清理时，文件移入对应卷的 `.CleanDiskVault`。

## Optional AI requests / 可选的 AI 请求

When you explicitly fetch or test models, or submit a folder review, CleanDisk connects to the HTTPS endpoint you configured and authenticates with the key you entered. For folder reviews it sends the selected model, response language, and per-item index, inferred category, rounded size in MiB, file count and an AppData flag. Those requests exclude full paths, file names and file contents. The endpoint and model are stored in app preferences. The key is kept in the current app session. The provider's own data policies govern requests it receives.

主动获取或测试模型、发起目录评估时，CleanDisk 会连接你配置的 HTTPS 服务，并用你输入的密钥认证。目录评估会发送模型、回复语言，以及每条记录的编号、推测类型、取整后的 MiB 大小、文件数和 AppData 标记。请求不含完整路径、文件名或文件内容。服务地址和模型保留在应用偏好中，密钥在本次会话中使用。服务方收到请求后的处理方式以其政策为准。

Workspace analysis sends a processed summary of the selected workspace and your question. Enter questions without private data. Automatic retries can resend the same processed request to the selected provider.

工作区 AI 分析发送经过处理的工作区摘要和你输入的问题。请避免在问题中填写隐私资料。模型截断时，自动重试可能将同一份处理后的请求再次发送给所选服务。

## Update checks / 更新检查

Update checks look up public release metadata on GitHub. The app compares versions locally and opens the official download page when requested. You can turn off automatic checks in Settings.

更新检查从 GitHub 查询公开的发行信息，并在本机比较版本。下载由用户打开官方发行页面后进行，可在「设置」关闭自动检查。

## Sharing details / 分享资料

Treat screenshots, exports, saved databases and quarantine files as sensitive. Before attaching an example to GitHub, remove account names, user names, device identifiers, personal or work paths, startup command arguments and credentials. Share a small synthetic example whenever possible.

截图、导出报告、快照数据库和隔离文件都有可能包含敏感信息。提交到 GitHub 前请去掉账号、用户名、设备标识、个人或企业路径、启动命令参数和凭证，优先分享最小的模拟样例。
