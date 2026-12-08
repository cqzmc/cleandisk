# Security and safety / 安全与误删报告

Use [Report a vulnerability](https://github.com/cqzmc/cleandisk/security/advisories/new) for a cleanup rule that may target user or system data, failed recovery that may cause data loss, protection bypasses, and other vulnerabilities. Use [GitHub Issues](https://github.com/cqzmc/cleandisk/issues) for ordinary bugs.

清理规则可能误删、还原流程可能丢失数据、保护条件可以被绕过或发现其他漏洞时，请使用 [GitHub 私密报告](https://github.com/cqzmc/cleandisk/security/advisories/new)。普通缺陷请提交到 [GitHub Issues](https://github.com/cqzmc/cleandisk/issues)。

Include the CleanDisk version or commit, Windows version and filesystem, affected operation, rule ID if available, expected and observed behavior, and a minimal sanitized example. If an operation may have moved valuable files, stop further cleanup and preserve the quarantine or relocation backup. Keep credentials, full reports, file contents and personally identifying paths out of report attachments.

报告请写明 CleanDisk 版本或提交号、Windows 版本和文件系统、涉及的操作、规则 ID（如有）、预期与实际行为，并优先提供脱敏的最小示例。如果重要文件可能已经被移动，请暂停后续清理，保留隔离区或搬家备份。请删除附件中的凭证、原始报告、文件内容和可识别个人的路径。

## Before using cleanup / 使用清理前

- Treat scan results and AI advice as information for review. Check the exact paths and what each action will do.
- Use a recoverable quarantine workflow for the first cleanup. Keep a separate backup for essential data.
- Publish findings after coordinating with the maintainers so users can update before details are shared.
- 扫描发现和 AI 建议都用于核查。请以实际路径和操作说明为准。
- 第一次清理宜使用可还原的隔离方式。重要数据请先单独备份。
- 请与维护者协调公开时间，给用户留出更新的时间。

The project is preparing its first public release. [Release notes](https://github.com/cqzmc/cleandisk/releases) will document known limitations and fixes.
