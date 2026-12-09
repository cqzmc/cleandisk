# CleanDisk 历史开发计划

> **项目根目录**：`CleanDisk 仓库根目录`  
> **技术栈**：Rust Workspace (6 Core Crates + Tauri 2) + Vue 3 + TypeScript + SQLite (WAL) + 原生 Win32 API  
> 本文保留早期的架构与实现计划。当前功能和操作以 [README](../README.md)、发行说明和代码为准。文中的清理与迁移验收场景使用独立的合成数据。

---

## 一、 核心战略决策与迭代优先级（已拍板锁定）

1. **Phase 1（P0 · 立即执行 — `v0.1.x` 首发安全底座闭环）**  
   优先修复红队代码审计发现的全部 **8 处安全与体验盲区**（`required_closed_processes` 链路断层、后台守卫误删运行中 VS Code 缓存、`AppProtector` 对未填 `InstallLocation` 及绿色免安装软件漏保、跨盘 `ReparseGraph` 冷启动失忆、`%TEMP%` 解包旧时间戳误删等），确保首发版本零误删、零状态撕裂。
2. **Phase 2（P1 · 核心增量 — `v0.2.0` 本土高频痛点覆盖）**  
   完成安全加固后，集中攻坚三大高感知空间回收能力：
   - **微信 / 企业微信 / QQ(NTQQ) / 钉钉 / WPS 专项治理**（核心杀手锏：聊天重复接收附件的**同盘 NTFS 无损硬链接去重**——不破坏聊天记录点击打开体验，物理空间只占 1 份；外加小程序/CEF/WPS 纯外围缓存安全隔离）；
   - **WSL2 / Docker Desktop 虚拟磁盘 (`ext4.vhdx`) 官方安全压缩执行器**；
   - **已卸载软件“孤儿残留”探测器**（IDE 孤儿 `workspaceStorage`、JetBrains 跨大版本旧索引、`AppData` / `ProgramData` 无主僵尸目录审计）。
3. **Backlog / 后期待开发项（Phase 3 & Phase 4 · 架构预留，暂不排入近期开发）**  
   - **MFT 极速统一索引 + 文件名/中文拼音首字母秒搜 + `Tantivy` 办公文档（Office/PDF/MD）落盘全文检索工作区 + USN 空间暴涨哨兵** 明确列为**后期规划代开发项**。
   - **已锁定权限与通信架构（方案 A）**：在现有 `elevated.rs` 安全命名管道基础上，演进为**可选安装的极轻量只读 Windows Service（读取 `$MFT` + `USN Journal`）+ 普通用户权限 Tauri UI 主进程**（全程零 UAC 弹窗，完整保留从搜索列表向微信/飞书/资源管理器拖拽文件的能力，并一次性消除“磁盘分析/规则清理/重复文件”三次重复爬盘）。

---

## 二、 现有代码库架构基线速览

在 `CleanDisk 仓库根目录` 中开展任何开发前，必须遵守现有分层边界与安全不变量：

### 2.1 Workspace 模块职责映射

| 模块路径 | 核心职责与关键文件 |
| :--- | :--- |
| `crates/cleandisk-core` | 底层模型 (`model.rs` `RiskTier::L0..L5`)、Win32 快速扫描 (`scanner.rs`)、4 阶段去重与硬链接合并 (`duplicates.rs`)、重解析点反向保护图 (`reparse.rs` `ReparseGraph`)、SQLite 快照与净增长对比 (`snapshot.rs`)、命名管道按需提权 (`elevated.rs`)、硬件与系统进程/启动项诊断 (`hardware.rs`, `system_diagnostics.rs`)。 |
| `crates/cleandisk-rules` | 声明式规则契约与静态不变量校验 (`schema.rs`)、内置规则加载 (`loader.rs`)、环境变量展开 (`env_resolver.rs`)、路径与跨盘镜像只读评估 (`evaluator.rs`)、带同级锚点校验的构建产物扫描 (`contextual.rs`)、1400+ 行通用缓存/工具链发现引擎 (`generic.rs`)。 |
| `crates/cleandisk-safety` | L0 + 注册表动态安装目录 + 运行时正则 + 凭据文件保护器 (`app_protector.rs`)、`PlanCanonical` SHA-256 审批哈希校验 (`approval.rs`)、跨进程命名互斥锁 (`mutex.rs`)、Windows Restart Manager 句柄/DLL 占用检测 (`lock_detector.rs`)、Electron `app.asar.unpacked` 灾后完整性校验 (`asar_verifier.rs`)。 |
| `crates/cleandisk-vault` | SQLite 隔离区会话管理 (`db.rs`)、同盘 O(1) 重命名隔离 + 跨盘 BLAKE3 校验隔离 + **72 小时冷却期防误清锁** + 不跟随重解析点的安全删树 `safe_remove_tree_no_follow` (`quarantine.rs`)、Windows `$Recycle.Bin` `$I*` 解析与配额保护 (`recycle_bin.rs`)。 |
| `crates/cleandisk-ops` | 6 道安全闸门执行管线 (`executor.rs`)、6 阶段 BLAKE3 校验 Junction 空间搬家状态机 (`relocate.rs`)、OneDrive `attrib +U -P` 云脱水 (`onedrive.rs`)、官方 DISM / `cleanmgr` / `Windows\Installer` 只读孤儿审计 / `DeleteProfileW` (`system_api.rs`)、M365 多账号审计 (`accounts.rs`)、Task Scheduler COM 防复发守卫 (`guard.rs`)。 |
| `crates/cleandisk-cli` | JSON/人类可读双模 CLI (`cleandisk.exe`)，同时承担 `--elevated-scan` 提权子进程与定时任务 `guard run` 入口。 |
| `rules/*.toml` | `00-protect-builtins.toml`（L0 硬护栏）、`10-windows-system.toml`、`20-ms365-accounts.toml`、`30-ai-agents.toml`、`40-dev-toolchains.toml`、`50-desktop-apps.toml`。 |
| `src-tauri` & `src` | Tauri 2 命令层 (`src-tauri/src/commands.rs`、零路径外发的脱敏 `ai_review.rs`)；Vue 3 前端（`App.vue`、`DiskAnalysis.vue`、`TreeMapCanvas.vue`、`ApprovalDrawer.vue`、`DuplicatesPanel.vue`、`RelocatePanel.vue`、`VaultRecyclePanel.vue`、`SystemPanel.vue`、`AiCleanupReview.vue`）。 |

### 2.2 不可违背的五条工程红线（Hard Invariants）

1. **执行器唯一信任源**：`execute_approved_plan` 只能从经 SHA-256 校验通过的 `CleanPlan.plan_canonical` 反序列化执行项，绝不读取 `actions_preview`。
2. **绝不跟随重解析点递归删除**：任何删除或回滚清理必须走 `cleandisk_vault::safe_remove_tree_no_follow`（对目录 Junction 仅调 `std::fs::remove_dir` 解绑联接本身，严禁伤及目标盘活数据）。
3. **绝不强杀用户进程**：遇到文件句柄/DLL 占用或宿主软件正在运行，一律安全跳过并在结果中汇报占用进程，严禁 `taskkill`。
4. **绝不产生云盘静默回水（Hydration）**：扫描、查重、评估时遇到 `FILE_ATTRIBUTE_OFFLINE (0x1000)` 或 `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS (0x400000)` 或 `IO_REPARSE_TAG_CLOUD*` 文件，严禁调用 `File::open` 读取内容触发后台下载。
5. **隐私零越界**：本地数据统一落盘 `%LOCALAPPDATA%\CleanDisk\state.db`（或便携模式 `data\state.db`）；可选 AI 评估请求严禁携带真实路径、用户名、文件名或文件内容。

---

## 三、 Phase 1 详细开发规范：`v0.1.x` 首发安全底座加固（P0）

本阶段共 **6 个开发任务（覆盖全部 8 处审计盲区）**，建议按顺序逐项提交并通过红队单测。

### Task 1.1：`required_closed_processes` 全链路贯通与目录级锁原子跳过

- **问题根因**：
  1. TOML 规则定义了 `required_closed_processes = ["chrome.exe"]` 等约束，`CandidateMatch` 也保留了该字段，但 `crates/cleandisk-safety/src/approval.rs` 的 `CleanActionItem` 缺失该字段，在 `commands.rs` 构建 `CleanPlan` 时被丢弃；
  2. Chromium `SimpleCache` / LevelDB 在进程运行期对大量 `f_000xxx` 数据文件不持有常驻句柄（索引在内存中），仅靠 Gate 4 抽样 32 个文件调 `RmGetList` 会放行未上锁文件，导致运行期“半删缓存目录”引发索引撕裂。
- **具体改动**：
  1. **`crates/cleandisk-safety/src/approval.rs`**：在 `CleanActionItem` 中新增：
     ```rust
     #[serde(default)]
     pub required_closed_processes: Vec<String>,
     ```
     同步更新 `src/types.ts` 的 `CleanActionItem` 接口，以及 `src-tauri/src/commands.rs`（`evaluate_cleanup_plan` 与 `build_custom_plan`）和 `crates/cleandisk-cli/src/main.rs` 中构造 `CleanActionItem` 的所有位置。
  2. **`crates/cleandisk-safety/src/lock_detector.rs`**：新增轻量进程快照函数 `snapshot_running_process_names() -> HashSet<String>`（在 Windows 下调用 `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)` + `Process32FirstW`/`Process32NextW`，提取小写进程可执行文件名如 `"chrome.exe"`，耗时 < 2 ms，无 WMI 开销）。同时为 `generic.rs` 发现的浏览器/常见客户端缓存路径内置常见宿主进程映射推断（如路径含 `\Google\Chrome\User Data\` 自动关联 `chrome.exe`，`\Microsoft\Edge\User Data\` 关联 `msedge.exe`，`\Cursor\` 关联 `cursor.exe`，`\Code\` 关联 `code.exe`）。
  3. **`crates/cleandisk-ops/src/executor.rs`**：
     - 在进入每次执行循环前采集一次 `running_procs = snapshot_running_process_names()`；
     - 在 Gate 4 最前端检查 `act.required_closed_processes`：若任一声明进程存在于 `running_procs` 中，**整条 `CleanActionItem` 直接标记 `status = "locked"` 跳过**，`detail` 明确返回 `"需先关闭运行中的应用: ..."`；
     - 强化 Gate 4 目录原子性：当 `act.path` 是无年龄过滤的缓存目录（如 `Cache`、`Code Cache`、`GPUCache`）且抽样或子文件 `detect_file_locks` 检出**任意 1 个被锁文件**时，**整条 Action 跳过**，禁止将部分未锁文件移走而留下被锁文件。

### Task 1.2：拆分 `vscode-ide-caches` 并加固后台守卫 `guard.rs`

- **问题根因**：`rules/30-ai-agents.toml` 中 `vscode-ide-caches` 标记了 `guard_eligible = true` 且未设 `min_age_days`，把 `%TEMP%\vscode-stable-*` 与 `%APPDATA%\Code\Cache`、`CachedData`、`logs` 混在一起，导致定时任务每 6 小时在 VS Code 运行中不经隔离区直接 `remove_file` 删掉 >7 天的 `CachedData`。
- **具体改动**：
  1. **`rules/30-ai-agents.toml`**：
     - 新增独立规则 `vscode-updater-temp`：`paths = ["%LOCALAPPDATA%\\Temp\\vscode-stable-*"]`，`tier = "L4"`，`min_age_days = 3`，`guard_eligible = true`；
     - 原 `vscode-ide-caches` 移除 `%LOCALAPPDATA%\\Temp\\vscode-stable-*`，保留 `%APPDATA%\Code\*` 缓存路径，**显式设置 `guard_eligible = false`**，保留 `required_closed_processes = ["Code.exe"]`。
  2. **`crates/cleandisk-rules/src/schema.rs`**：在 `RulePack::validate()` 中新增安全不变量——**凡是 `guard_eligible == true` 的规则，必须显式声明 `min_age_minutes` 或 `min_age_days`，且若声明了 `required_closed_processes` 则守卫执行时必须跳过运行中进程**。
  3. **`crates/cleandisk-ops/src/guard.rs`**：`run_guard_cycle` 启动时获取 `snapshot_running_process_names()`，若规则的 `required_closed_processes` 命中活跃进程则整条跳过。

### Task 1.3：`AppProtector` 注册表回退解析 + 便携软件嗅探 + 模糊缓存降级

- **问题根因**：
  1. `app_protector.rs::discover_registry_install_locations()` 只读 `InstallLocation`，漏掉了约 40% 只填 `DisplayIcon` / `UninstallString` 的安装包以及所有绿色便携软件、Scoop 应用与 Steam 游戏目录；
  2. `generic.rs` 将模糊目录名 `cache` / `caches` / `thumbnails` 放在 `L4`（默认勾选、无年龄门槛）。
- **具体改动**：
  1. **`crates/cleandisk-safety/src/app_protector.rs`**：
     - 当注册表项的 `InstallLocation` 为空时，依次尝试解析 `DisplayIcon`（剥离尾部 `,0` 图标序号及引号）和 `UninstallString`（提取首个 `.exe` 完整路径）；
     - 过滤系统卸载宿主（路径位于 `%WINDIR%`、文件名为 `msiexec.exe` / `rundll32.exe` / `cmd.exe` / `powershell.exe`），取可执行文件的父目录（若父目录名为 `bin` 则再取上一级但需校验非盘符根、非 `Users\<user>`、非 `AppData\Local` 顶层，且路径层级 >= 2），加入 `dynamic_app_roots_lower`。
  2. **`crates/cleandisk-rules/src/generic.rs`**：
     - 新增便携应用/游戏程序根嗅探 `looks_like_app_binary_root(dir: &Path) -> bool`：仅在非 `AppData` / 非 `.cache` 路径下浅探前 64 个直接子项；若目录内同时存在 `.exe` 与应用运行时特征文件（`.dll`、`app.asar`、`*.pak`、`UnityPlayer.dll`、`steam_appid.txt`、`unins000.exe`、`uninstall.exe`），判定该目录为**便携软件/游戏安装根目录**，在 `walk_dir` 中直接停止下钻（不再进去乱抓其内部的 `cache` / `logs` / `thumbnails`）！
     - 将 `AMBIGUOUS_APP_CACHES` (`"cache"`, `"caches"`, `"thumbnails"`) 从 `GenericGroup::AppCaches` (`L4`, `opt_in_only = false`) 拆分为新的 `GenericGroup::AmbiguousCaches`：**设为 `RiskTier::L3`、`opt_in_only = true`、`min_age_days = Some(7)`**；仅保留 `UNAMBIGUOUS_APP_CACHES`（`gpucache`, `code cache`, `dawncache`, `cache_data`, `d3dscache` 等）在 `L4` 默认勾选。

### Task 1.4：跨盘 `ReparseGraph` 冷启动实时补扫

- **问题根因**：`commands.rs::current_reparse_graph` 只从缓存与 SQLite 历史全盘快照读取 `reparse_edges`。用户未扫 C 盘而直接扫 D 盘清理时，C→D 的跨盘 Junction 边缺失。
- **具体改动**：
  1. **`crates/cleandisk-core/src/reparse.rs`**：新增 `probe_user_and_programdata_reparse_edges() -> Vec<ReparseEdge>`，使用 `FindFirstFileExW` 快速定向扫描 `%USERPROFILE%`（最大深度 5，跳过普通深层文件，仅下钻目录并捕获 `FILE_ATTRIBUTE_REPARSE_POINT` 调 `read_reparse_target`；对 `node_modules` 仅检查其直接子项及 `@scope/*` 是否为联接而不深入依赖包内部，确保总耗时 < 150 ms）以及 `%PROGRAMDATA%`（最大深度 3）。
  2. **`src-tauri/src/commands.rs` & `crates/cleandisk-cli/src/main.rs`**：在构建 `current_reparse_graph` 时，无条件合并 `probe_user_and_programdata_reparse_edges()` 的实时结果，彻底消除冷启动与新建联接后的保护盲区。

### Task 1.5：`%TEMP%` 与定时守卫“旧包新解”双时间戳防护

- **问题根因**：解压预览或 PyInstaller 单文件程序运行期解包到 `%TEMP%\_MEIxxxxxx` 时，文件保留归档内的旧 `modified()` 时间戳，仅 `created()` 是当前时间，导致运行中被删。
- **具体改动**：
  1. 在 `evaluator.rs::measure_path_readonly_cancelable`、`executor.rs::collect_eligible_targets`、`guard.rs::sweep_aged_files_safely` 中，提取统一辅助函数 `effective_item_timestamp(md: &Metadata, parent_created: Option<SystemTime>) -> Option<SystemTime>`，取 **`max(md.modified(), md.created(), parent_created)`** 与 `cutoff` 比较！
  2. `rules/10-windows-system.toml` 的 `win-user-temp-old` 将 `exclude_patterns` 扩展为：`["*DiagOutputDir*", "*cursor-sandbox-cache*", "*\\_MEI*"]`。

### Task 1.6：驱动目录收敛、多盘 `SameVolume` 动态分桶与低空间跨盘引导

- **具体改动**：
  1. **`rules/10-windows-system.toml`**：将 `win-driver-extract-residue` 设为 `opt_in_only = true`，并将 `%SYSTEMDRIVE%\\Intel` 收敛为 `["%SYSTEMDRIVE%\\SWSetup", "%SYSTEMDRIVE%\\NVIDIA\\DisplayDriver", "%SYSTEMDRIVE%\\AMD"]`（避免误触 `C:\Intel` 下的开发工具链）。
  2. **`crates/cleandisk-ops/src/executor.rs` & `crates/cleandisk-vault/src/quarantine.rs`**：在 `VaultMode::SameVolume` 下，不再只取第一个 Action 的盘符作为单一 `vault_base`，而是按每个目标文件/目录自身的盘符动态落入 `<ItemDrive>:\.CleanDiskVault\<session_id>\...`（`vault_items` 表本就逐条记录绝对路径 `orig_path` 与 `vault_path`，`rollback_session_items` 与 `purge_session` 同步兼容多盘 `vault_root` 清理），彻底杜绝混合盘计划下的 `EXDEV` 跨卷重命名失败。
  3. **`src/components/ApprovalDrawer.vue`**：当待清理盘剩余可用空间 `< 10 GiB`（或 `< 8%`）且本机存在另一块剩余空间充足的固定 NTFS 分区（如 `D:\`）时，在抽屉顶部显著提示：“当前磁盘空间告急：同盘隔离需等待冷却期清空后才释放空间，**推荐切换为「跨盘安全隔离至 D:」立即释放本盘空间并保留完整还原能力**”，并提供一键切换按钮。

---

## 四、 Phase 2 详细开发规范：`v0.2.0` 本土高频痛点覆盖（P1）

完成 Phase 1 并通过全部测试后，推进以下三大本土核心模块。

### Feature 2.1：国民 IM / 办公软件专项治理与“重复附件无损硬链接去重”

#### 1) 设计目标
解决中国 Windows 用户最大的空间痛点（微信、企业微信、QQ/NTQQ、钉钉、WPS 动辄占 50~200 GB），严守**“绝不触碰聊天记录数据库与登录态，不让聊天窗口里的历史文件变成已过期”**的底线。

#### 2) 后端模块设计：`crates/cleandisk-ops/src/chat_apps.rs` + `rules/55-china-office-im.toml`
- **动态数据目录探测器 `discover_im_storage_roots() -> Vec<ImStorageRoot>`**（自动追踪用户自定义迁移到 D/E 盘的路径）：
  - **微信经典版 (`WeChat`)**：读取 `%APPDATA%\Tencent\WeChat\All Users\config\3ebffe94.ini`（若内容为 `MyDocument:` 则指向 `Documents\WeChat Files`，否则为自定义绝对路径）+ 注册表 `HKCU\Software\Tencent\WeChat` (`FileSavePath`)；
  - **微信 4.0+ (`xwechat`)**：读取 `%APPDATA%\Tencent\xwechat\config\*.ini` 及默认 `%USERPROFILE%\Documents\xwechat_files`；
  - **企业微信 (`WXWork`)**：读取注册表 `HKCU\Software\Tencent\WXWork` (`DataRootPath`) 及默认 `%USERPROFILE%\Documents\WXWork`；
  - **QQ / NTQQ**：读取 `%PUBLIC%\Documents\Tencent\QQ\UserDataInfo.ini` 及默认 `%USERPROFILE%\Documents\Tencent Files`；
  - **钉钉 (`DingTalk`) & 飞书 (`Feishu/Lark`)**：检测默认下载接收目录与 AppData 数据目录。
- **结构化产出 `ImStorageAudit`**：
  ```rust
  pub struct ImAppSummary {
      pub app_id: String,               // "wechat" | "xwechat" | "wxwork" | "ntqq" | "dingtalk"
      pub app_name_zh: String,
      pub root_path: String,
      pub chat_db_protected_bytes: u64, // Msg / db_storage (L0 永久保护展示，给足用户安全感)
      pub attachment_dirs: Vec<String>, // FileStorage\File, FileStorage\Video, FileRecv 等
      pub attachment_bytes: u64,
      pub pure_cache_dirs: Vec<String>, // WMPFRunningCache, CefResources, Temp, Crash 等可安全隔离项
      pub pure_cache_bytes: u64,
      pub is_on_system_drive: bool,     // 若在 C 盘，提供引导提示使用客户端自带迁移或外围降载
  }
  ```
- **核心交互闭环 —— 聊天重复附件“无损硬链接合并”**：
  - 在 `DuplicatesPanel.vue` 顶部新增一键场景预设胶囊：**`[💬 微信/企微/QQ 重复附件无损瘦身]`** + **`[📥 下载目录与桌面重复安装包]`**；
  - 点击后自动调用 Tauri 命令 `discover_im_attachment_dirs()` 填入本机所有 IM 的 `File` / `Video` / `FileRecv` 真实路径并启动 4 阶段查重（`duplicates.rs` 已内置 `looks_like_duplicate_name` 惩罚因子，会**自动推荐保留不带 `(1)` / `(2)` / `- 副本` 的最早原名文件**！）；
  - 当重复文件位于同一 NTFS 分区时，默认高亮推荐 **“无损硬链接合并 (`dedupe_file_with_hardlink`)”**：合并后 `方案.pdf`、`方案(1).pdf`、`方案(2).pdf` 三个路径在文件系统上全部保留，用户在微信任意群聊点历史气泡均能直接打开文件，但磁盘物理块立刻释放 2/3！
- **新增 `rules/55-china-office-im.toml` 纯技术缓存规则**（严格 `required_closed_processes` + `L0` 保护 `Msg/*.db`）：
  - 微信小程序与内置浏览器缓存：`%APPDATA%\Tencent\WeChat\XPlugin\Plugins\WMPFRuntime` 旧日志、`WMPFRunningCache`；
  - 钉钉运行缓存与日志：`%APPDATA%\DingTalk\Cache`、`Code Cache`、`GPUCache`、`logs`（需关闭 `DingTalk.exe`）；
  - 腾讯会议日志与崩溃包：`%APPDATA%\Tencent\WeMeet\App\Logs`、`CrashSight`（`min_age_days = 7`）；
  - WPS Office 缓存与历史备份：`%LOCALAPPDATA%\Kingsoft\WPS Office\*\office6\addons\pool`（升级补丁池，`L4`）、`%APPDATA%\kingsoft\office6\backup`（`L3`, `opt_in_only = true`, `min_age_days = 30`，保留近 30 天自动备份）；
  - 百度网盘 / 夸克网盘 / 网易云音乐渲染与网页缓存（保护下载数据目录与离线歌单，仅清 Chromium `Cache` / `GPUCache` / `Code Cache` / `Crashpad`）。

---

### Feature 2.2：WSL2 / Docker Desktop 虚拟磁盘 (`ext4.vhdx`) 安全压缩执行器

#### 1) 设计目标
将目前 `40-dev-toolchains.toml` 中仅作文字提示的 `dev-wsl2-docker-vhdx` 升级为像 `DISM` 一样可直接在 UI 与 CLI 中安全执行、能一次性回收 20~80 GB 虚占空间的官方级工具。

#### 2) 后端模块设计：`crates/cleandisk-ops/src/vhdx.rs`
- **发现接口 `inspect_wsl_vhdx_disks() -> Vec<VhdxDiskInfo>`**：
  - 枚举 `HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss\*` 读取 `DistributionName`、`BasePath`、`State`；检查 `<BasePath>\ext4.vhdx` 物理大小与稀疏属性；
  - 检查 Docker Desktop 默认与常见路径（`%LOCALAPPDATA%\Docker\wsl\data\ext4.vhdx`、`%LOCALAPPDATA%\Docker\wsl\disk\docker_data.vhdx`）；
  - 调用 `wsl.exe --list --running` 判断当前哪些发行版处于运行态。
- **压缩执行接口 `compact_vhdx_disk(vhdx_path: &Path, dry_run: bool) -> Result<VhdxCompactReport, String>`**：
  - **前置安全校验**：
    1. 校验路径后缀为 `.vhdx`、文件存在且不为重解析点，获取 `MutationLockGuard`；
    2. 调用 `detect_file_locks(&[vhdx_path])`：若 `vmwp.exe` / `wslservice.exe` / `com.docker.backend.exe` 仍持有该 `.vhdx` 句柄，若用户未勾选 `allow_wsl_shutdown` 则立即返回阻断提示；若用户已明确授权关闭 WSL，则先执行 `wsl.exe --shutdown` 并轮询等待句柄释放（最多 15 秒，严禁强杀 `vmwp.exe`！超时则中止报错）。
  - **双通道官方压缩（需管理员权限，未提权时通过类似 `elevated.rs` 的命名管道提权子命令 `--elevated-compact-vhdx` 执行）**：
    1. 优先尝试 `Optimize-VHD -Path '<vhdx>' -Mode Full`（若系统安装了 Hyper-V PowerShell 模块）；
    2. 通用保底通道（所有 Windows 10/11 家庭版/专业版/企业版均内置）：向 `%TEMP%` 写入受限临时脚本调用 `diskpart.exe /s <script>`：
       ```text
       select vdisk file="<escaped_vhdx_path>"
       attach vdisk readonly
       compact vdisk
       detach vdisk
       exit
       ```
       注意：**全程 `attach vdisk readonly`（只读挂载）**，绝不修改 `ext4` 内部任何超级块或用户数据，仅由 Windows 虚拟磁盘驱动回收零页块！
  - **结果汇报**：对比压缩前后文件 `GetCompressedFileSizeW` / `metadata().len()`，返回 `before_bytes`、`after_bytes`、`freed_bytes`、`elapsed_ms`。
- **前端挂载位置**：在 `SystemPanel.vue`（系统维护区）及 `DiskAnalysis` / `Cleaner` 命中 `dev-wsl2-docker-vhdx` 卡片的操作按钮上提供 **“一键安全压缩虚拟磁盘”** 弹窗（清晰展示当前运行中的 WSL 实例与预计停机提示）。

---

### Feature 2.3：已卸载软件“孤儿残留（Orphaned Leftovers）”探测器

#### 1) 设计目标
精准揪出“软件或项目早就删了，却在 `AppData` / `ProgramData` 里留下几百 MB 到十几 GB 僵尸目录”的隐形空间杀手，同时通过分层置信度彻底杜绝误报正在使用的绿色软件。

#### 2) 后端模块设计：`crates/cleandisk-ops/src/orphans.rs`
分为 **“高确定性专项孤儿（Confidence: High）”** 与 **“启发式无主目录审计（Confidence: Review）”** 两档，**所有清理动作 100% 强制走 72h 隔离区（绝不直删）**：

1. **高确定性专项孤儿 1 —— VS Code / Cursor / Windsurf / Trae / Antigravity 孤儿 `workspaceStorage`**：
   - 遍历 `%APPDATA%\<IDE>\User\workspaceStorage\<hash>\workspace.json`；
   - 解析 `folder` 或 `workspace` 字段：
     - **关键安全豁免**：若 URI scheme **不是** `file://`（例如 `vscode-remote://`、`wsl+ubuntu`、`ssh-remote`、`dev-container`），**一律跳过不报**（远程目录不在本地磁盘，不能误判为已删除！）；
     - 若为本地 `file:///d%3A/projects/old-demo`：URL 解码为本地 Windows 路径（如 `D:\projects\old-demo`）；若该驱动器当前在线（Fixed NTFS 卷已挂载，防止移动硬盘未插时误判！）且该路径 `!Path::exists()`，同时该 `<hash>` 目录最后修改时间 `> 14 天`，则标记为 **`High` 置信度孤儿工作区状态缓存**。
2. **高确定性专项孤儿 2 —— JetBrains 全家桶历史旧版本冗余目录**：
   - 扫描 `%LOCALAPPDATA%\JetBrains\<Product><YYYY.M>` 与 `%APPDATA%\JetBrains\<Product><YYYY.M>`（如 `IntelliJIdea2024.2`、`PyCharm2025.1`、`RustRover2025.2`）；
   - 按 `<Product>` 分组解析版本号 `(year, minor)`：当同产品存在更高版本目录正在使用，且旧版本目录内最新文件修改时间 `> 30 天` 时，标记为 **`High` 置信度旧版 IDE 遗留缓存**。
3. **启发式无主 AppData / ProgramData 孤儿审计（`Review` 档，仅在专门面板或 `opt_in_only` 展示）**：
   - **构建本机活跃软件全景指纹库 `InstalledSoftwareIndex`**：
     - 注册表三大 `Uninstall` 键的 `DisplayName`、`Publisher`、`InstallLocation`、`DisplayIcon`、`UninstallString` 分词词根；
     - MSIX / Appx 已安装包家族名（枚举 `%LOCALAPPDATA%\Packages` 对应注册表 `AppxAllUserStore` / 当前用户包注册表）；
     - 开始菜单与桌面所有 `.lnk` 快捷方式名称与目标路径词根；
     - `Program Files`、`Program Files (x86)`、`%LOCALAPPDATA%\Programs` 现存一级/二级目录名；
     - 当前运行进程名与 Windows 服务可执行路径词根。
   - **候选筛选严苛门限（宁漏勿误）**：
     - 仅检查 `%APPDATA%`、`%LOCALAPPDATA%`、`%PROGRAMDATA%` 下体积 `>= 50 MiB`、**整个子树内最新文件修改时间 `> 60 天`**、且子树内**不包含任何 `.exe` 可执行文件**（排除装在 AppData 里的便携软件本体）、未被任何 `ReparseGraph` 指向的目录；
     - 硬性豁免系统与基础生态厂商根（`Microsoft`, `Windows`, `Packages`, `ConnectedDevicesPlatform`, `Comms`, `D3DSCache`, `NVIDIA`, `AMD`, `Intel`, `Google`, `Mozilla`, `Apple`, `CleanDisk`, `Temp` 等）；
     - 目录名及父级厂商名与 `InstalledSoftwareIndex` 做归一化词根匹配均无交集时，输出 `OrphanCandidate`（附大小、文件数、最后活跃距今天数、推断原软件名），供用户勾选后送入 72h 隔离区。

---

## 五、 Backlog 后期待开发项（Phase 3 & 4）：MFT 秒搜与 Tantivy 全文检索架构预留

> **状态声明**：本章节属于**后期演进储备（Deferred Backlog）**，在 Phase 1 与 Phase 2 交付稳定前**不启动编码**。此处完整固化已确认的 **“方案 A”** 架构规范，确保前期代码演进方向与之兼容。

### 5.1 为什么采用“方案 A（轻量只读 Windows Service + 普通权限 UI 命名管道）”

1. **零 UAC 弹窗 + 保留文件拖拽交互**：读取 NTFS `$MFT` 与 `USN Journal` 需要管理员/SYSTEM 权限；但若把 Tauri GUI 主程序提权运行，Windows UIPI（用户界面特权隔离）会直接禁止用户在普通权限的微信、飞书、资源管理器与 CleanDisk 窗口之间拖拽文件。通过一个 `< 2 MB` 的只读本地服务 `cleandisk-index-svc`（复用并演进 `crates/cleandisk-core/src/elevated.rs` 的 SDDL 命名管道鉴权机制），主窗口保持普通用户权限，体验与 Everything Service 一致。
2. **一套索引底座消灭“三次重复爬盘”**：
   - 服务启动时顺序流式读取各固定 NTFS 分区的 `$MFT`（200 万文件 `< 2 秒`），在紧凑 Arena 内存结构（`~50 MB / 百万文件`）中维护全盘路径树、物理大小、时间戳、硬链接计数与全局 `ReparseGraph`，随后挂接 `FSCTL_READ_USN_JOURNAL` 实时消费增量文件增删改事件（空闲 CPU 0%）；
   - `DiskAnalysis`、`generic.rs` 规则评估、`duplicates.rs` 首轮同大小分桶、以及全局文件搜索全部直接查询该内存图谱；非 NTFS 卷（exFAT / 网络盘）或用户未开启服务时，无缝回退现有 `FindFirstFileExW` 扫描器。

### 5.2 三层混合检索设计（标题拼音秒搜 + 零内存膨胀正文全文检索）

1. **第一层：全盘文件名 + 中文拼音首字母毫秒级检索**
   - 索引构建时为含中文的文件/目录名预计算紧凑拼音全拼与首字母掩码（如 `年度财务预算.xlsx` → 支持输入 `ndcwys` 或 `预算 xlsx >1mb` 秒出）；
   - 前端新增第四大工作区 **`search`（极速检索）** 及全局热键（如 `Alt + Space`）悬浮搜索框，支持在搜索结果上直接执行“打开位置 / 拖拽发送 / 查看重复副本 / 一键搬家”。
2. **第二层：基于 `Tantivy` 的高价值资料域“落盘全文检索”（拒绝内存爆炸）**
   - **清理规则反向剪枝（核心壁垒）**：直接复用 `AppProtector` + `generic.rs` 的 `HARD_SKIP_DIRS` 与缓存分类器，**自动排除 100% 的系统目录、`AppData` 缓存、`node_modules`、`target`、`.git`、日志与构建产物**；
   - **聚焦用户知识资产域**：默认仅对 `Desktop`、`Documents`、`Downloads`、`discover_im_storage_roots()` 发现的微信/企微/飞书接收目录、以及用户手动添加的工作目录建立正文索引；
   - **纯 Rust 流式正文提取与 `mmap` 落盘**：支持 `.docx` / `.xlsx` / `.pptx`（ZIP+XML 流式读取）、`.pdf`、`.md` / `.txt` / `.csv` 及常见代码文件（单文件上限 50 MB）；倒排索引通过 `tantivy` 压缩落盘至 `%LOCALAPPDATA%\CleanDisk\content_index`（空闲物理内存增量 `< 15 MB`），查询时毫秒级返回命中正文摘要与关键词高亮。
3. **第三层：USN 空间暴涨哨兵**
   - 基于 USN Journal 聚合单日目录净写入量，当某缓存/日志目录短时间异常暴涨（如 `> 5 GiB/h`）时主动推送治理卡片。

---

## 六、 开发验证清单与新窗口开工指引

### 6.1 构建与测试标准命令（在 `CleanDisk 仓库根目录` 下执行）

```powershell
# 1. 全工作区 Rust 单元测试与安全闸门红队回归测试（每次改动必跑）
cargo test --workspace

# 2. Rust Clippy 静态检查
cargo clippy --workspace --all-targets

# 3. 前端 TypeScript 类型检查与打包验证
pnpm build

# 4. 启动 Tauri 桌面开发联调
pnpm tauri dev

# 5. CLI 端到端只读验证
cargo run -p cleandisk-cli -- --json volumes
cargo run -p cleandisk-cli -- --json plan C: --out test-plan.json
```

### 6.2 验收红线（Definition of Done）

- **Phase 1 完成标准**：
  - [ ] `CleanActionItem` 包含 `required_closed_processes` 且受 `PlanCanonical` SHA-256 保护；当 `chrome.exe` / `Code.exe` / `Cursor.exe` 正在运行时执行对应清理计划，100% 返回 `locked` 整项跳过，0 个文件被移动；
  - [ ] `rules/30-ai-agents.toml` 中 `%APPDATA%\Code\*` 不再具有 `guard_eligible = true`，运行 `cleandisk guard run --dry-run` 绝不触碰 `%APPDATA%\Code`；
  - [ ] 注册表仅含 `DisplayIcon` / `UninstallString`（无 `InstallLocation`）的测试应用目录，以及含 `.exe + .dll` 的免安装便携软件目录，在 `generic.rs` 全盘扫描下内部 `cache` 目录 100% 不进入默认 `L4` 清理列表；
  - [ ] 清空 SQLite `snapshots` 表模拟全新安装冷启动，在 C 盘用户目录深层（深度 4）创建指向 `D:\test_live_target` 的 NTFS Junction，直接对 `D:` 运行 `evaluate_cleanup_plan` 与 `execute_cleanup_plan`，`D:\test_live_target` 100% 被 `ReparseGraph` 拦截保护；
  - [ ] 在 `%TEMP%\_MEI12345` 或刚创建（`CreationTime = now`）但 `LastWriteTime = 30 天前` 的测试文件上运行 `Temp` 清理与 `guard run`，文件 100% 豁免保留；
  - [ ] 单份自定义 `CleanPlan` 同时包含 `C:\...` 与 `D:\...` 候选路径时，`SameVolume` 隔离与一键回滚均 100% 成功，无跨卷 `rename` 报错。
- **Phase 2 完成标准**：
  - [ ] 本机微信/企微/QQ（含迁至 D 盘的自定义路径）的聊天数据库被识别为 `L0` 保护，重复接收附件可通过 `DuplicatesPanel` 一键完成同盘硬链接无损去重且原路径文件均可正常打开；
  - [ ] WSL2 / Docker `ext4.vhdx` 能准确列出体积与运行态，并在测试/本机环境通过只读 `diskpart compact vdisk` / `Optimize-VHD` 安全完成收缩；
  - [ ] 已删除本地文件夹的 IDE `workspaceStorage`（排除 `vscode-remote://`）与旧版本 JetBrains 目录可被准确识别并支持送入 72h 隔离区及一键还原。
