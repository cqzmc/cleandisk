---
name: cleandisk
description: Safe, fast, rollback-first Windows disk analyzer, cleaner, and NTFS Junction relocator powered by CleanDisk Rust CLI (`cleandisk.exe --json`). Use when the user asks to analyze why C: drive is full, inspect OneDrive cloud placeholders vs real disk usage, clean AI Agent / dev caches safely with rollback, audit Outlook .ost/.pst & Windows user profiles, or relocate large folders like `.codex` / `.ollama` / `.android/avd` to D: drive.
---

# CleanDisk Agent Skill

Use `cleandisk.exe --json` instead of ad-hoc PowerShell `Remove-Item` commands. Every cleanup follows a strict **read-only scan → cryptographic `ApprovalHash` confirmation → Quarantine Vault (72h cooling lock) → Electron `app.asar.unpacked` post-flight check** pipeline.

## Hard Rules

1. **Always start read-only**: Run `scan`, `plan`, `accounts`, `msi-audit`, or `verify-apps` first. Never mutate without explicit user confirmation.
2. **Require a fresh preview**. Generate a plan with `cleandisk --json plan C: --out plan.json`. Run `execute --dry-run` and present the actual scope, skipped items, destination and risks. Only after explicit approval use the returned `preflight_token` with the same plan, approval hash and options within 10 minutes. If rejected, preview and ask again. Never switch to permanent deletion on failure.
3. **Never delete OneDrive files directly**: Use `cleandisk dehydrate "<OneDrivePath>" --min-age-days 30 --dry-run` first, then execute without `--dry-run` to free local space with zero cloud loss.
4. **Never hand-delete `WinSxS`, `C:\Windows\Installer`, `.pst`, or `C:\Users\*`**: Use `cleandisk dism`, `cleandisk msi-audit`, and `cleandisk delete-profile`.
5. **Relocate large AI/dev homes instead of deleting**: Use the 6-stage `cleandisk relocate` state machine (`create → copy → check → sync → link → cleanup / rollback`).

## Command Reference

```powershell
# 1. Read-only analysis & net-growth attribution
cleandisk --json volumes
cleandisk --json scan C:\ --depth 4 --save
cleandisk --json diff
cleandisk --json accounts
cleandisk --json verify-apps
cleandisk --json msi-audit

# 2. Two-phase approved cleanup (defaults to Same-Volume O(1) Vault + 72h cooling lock)
cleandisk --json plan C: --out plan.json
cleandisk --json execute --plan plan.json --approve <hash> --track same-volume --dry-run
# After explicit user confirmation
cleandisk --json execute --plan plan.json --approve <hash> --track same-volume --preflight-token <preflight_token>

# 3. Vault rollback & Recycle Bin $I* surgical management
cleandisk --json vault list
cleandisk --json vault rollback <session_id>
cleandisk --json recycle quota C:
cleandisk --json recycle list C:

# 4. Safe 6-stage Junction relocation (.codex / .ollama / .android\avd -> D:)
cleandisk --json relocate create "C:\Users\<user>\.codex" "D:\AppData\.codex"
cleandisk --json relocate run <job_id> --stage copy
cleandisk --json relocate run <job_id> --stage check
cleandisk --json relocate run <job_id> --stage sync
cleandisk --json relocate run <job_id> --stage link
# After user verifies app works:
cleandisk --json relocate run <job_id> --stage cleanup
# Or revert cleanly before cleanup:
cleandisk --json relocate run <job_id> --stage rollback
```
