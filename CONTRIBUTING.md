# Contributing to CleanDisk / 贡献指南

Use [Issues](https://github.com/cqzmc/cleandisk/issues) for product bugs, improvements and rule proposals. See [SECURITY.md](SECURITY.md) if a change may expose user data or cause data loss. The [Code of Conduct](CODE_OF_CONDUCT.md) applies to all project spaces.

普通缺陷、功能建议和新增规则可通过 Issue 交流。可能误删、导致数据丢失或暴露敏感信息的问题，请使用[私密安全报告](SECURITY.md)。

## Cleanup rules / 清理规则

A cleanup rule proposal needs:

1. Application and version, Windows version and a vendor document or repeatable observation supporting the proposed path.
2. The exact environment-relative path, rule category, risk tier, rebuild cost, minimum age, exclusions and any application-close requirements. Use variables such as `%LOCALAPPDATA%` or `%TEMP%`.
3. A description in English and Chinese covering what will move or be removed, when it is regenerated and what users may have to download or rebuild.
4. A read-only preview and a small fixture with an expected match and a near match that must be preserved. If execution or restore changes, include the corresponding test results.

规则应限定到具体应用、已确认的位置和可重建的内容。路径使用环境变量，例证注明软件版本，避免提交个人路径或真实日志。对同名目录需设置项目上下文，例如兄弟文件标记。运行时、凭证、用户业务数据、系统组件、安全软件数据或云同步目录优先按保护或只读方式处理。风险或归属不清的目录先保留为观察项。

Name-based signals such as `Cache` and `Logs` warrant human review. Enable default selection only for well-understood, versioned, reproducibly regenerable content with a clear retention policy. System-managed storage follows its supported Windows workflow.

## Verify a change

Run checks on Windows once the source is available. Run Rust tests in series because some Windows mutation tests share a named lock.

```powershell
pnpm install --frozen-lockfile
pnpm typecheck
pnpm build
cargo fmt --all -- --check
cargo clippy --workspace --exclude cleandisk-gui --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
```

For filesystem operations, use disposable fixtures. Test failures and recovery with synthetic files before making claims about safe execution. Describe in the pull request which workflows were tested on Windows and where coverage depends on mocks.
