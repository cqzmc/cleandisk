import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "./format";
import { requestConfirm } from "./uiFeedback";
import type { CleanPlan, PlanExecutionResult, VaultMode } from "./types";

interface Destination {
  track_mode: VaultMode;
  cross_vault_drive: string | null;
  cooling_hours: number;
}

type Scope = Destination & (
  | { plan: CleanPlan; approval_hash: string }
  | { pairs: { keep_path: string; dup_path: string; expected_hash: string }[] }
);

export class CleanupCheckError extends Error {
  constructor(message: string, readonly problems: { path: string; reason: string }[]) {
    super(message);
  }

  toString() {
    const first = this.problems[0];
    return first ? `${this.message} ${first.reason} · ${first.path}` : this.message;
  }
}

function pathCheckError(error: unknown, locale: "zh" | "en") {
  const payload = String(error).split("\nCLEANDISK_PATHS:")[1];
  if (!payload) return;
  const t = (zh: string, en: string) => locale === "zh" ? zh : en;
  try {
    const problems = Object.entries(JSON.parse(payload) as Record<string, string>).map(([path, detail]) => {
      let reason = t("无法读取，请检查文件是否可用", "Could not read this item");
      if (detail === "locked" || /os error (32|33)\b/.test(detail))
        reason = t("文件被占用，请先关闭相关应用", "In use. Close the related app");
      else if (/os error 5\b/.test(detail))
        reason = t("当前账户没有读取权限", "Read access denied");
      else if (/Cloud or pinned/.test(detail))
        reason = t("云端或固定保留的文件已受保护", "Cloud or pinned files are protected");
      else if (/changed|os error (2|3)\b/i.test(detail))
        reason = t("文件内容或可处理范围有变化", "Contents or eligible files changed");
      return { path, reason };
    });
    if (problems.length) return new CleanupCheckError(
      t(`${problems.length} 个路径未通过核对，本次未处理任何文件。`,
        `${problems.length} path(s) failed verification. No files were processed.`), problems);
  } catch { /* Fall back to a regular error if the response is malformed. */ }
}

export function cleanupError(error: unknown, locale: "zh" | "en"): string {
  const message = String(error);
  if (locale !== "zh") return message;
  if (/Recycle Bin|Recycling is disabled/i.test(message)) {
    return "回收站不可用或剩余容量不足。请减少选择、改用隔离区或取消。";
  }
  if (/preflight cancelled/i.test(message)) return "已取消核对。";
  if (/preflight check expired/i.test(message)) return "本次核对已超过 10 分钟，请重新核对后确认。";
  if (/inputs changed after the preflight/i.test(message)) return "文件、磁盘或清理方式已变化，本次未执行。请重新核对清单。";
  if (/preflight token is required/i.test(message)) return "本次缺少核对记录，请重新核对后确认。";
  if (/could not check directory|cannot verify|changed during/i.test(message))
    return "无法读取或核实文件，请检查占用情况和读取权限。" + message;
  if (/cross-drive|cross-volume|space for quarantine|source volume/i.test(message)) {
    return "请检查来源盘和隔离盘是否可用，并确认隔离盘空间充足。";
  }
  return message;
}

// Only an explicit action starts a read-only check. Keep the token local to
// this confirmation, never in component preferences or across retries.
export async function checkedCleanup(
  scope: Scope,
  locale: "zh" | "en",
  current: () => boolean,
  onExecute: () => void,
  excludedCount = 0
): Promise<PlanExecutionResult | null> {
  const t = (zh: string, en: string) => locale === "zh" ? zh : en;
  if ("plan" in scope && scope.track_mode === "permanent_delete") {
    // The explicit Confirm button is the only prompt. The backend owns both
    // passes, so a retry can never silently authorize a new set of files.
    if (!current()) return null;
    onExecute();
    return invoke<PlanExecutionResult>("execute_cleanup_plan", {
      request: { ...scope, confirmed_permanent: true, dry_run: false, expected_preflight: null },
    }).catch(error => { throw cleanupError(error, locale); });
  }
  const command = "pairs" in scope ? "quarantine_duplicate_files" : "execute_cleanup_plan";
  const run = (token: string | null) => invoke<PlanExecutionResult>(command, {
    request: { ...scope, dry_run: token === null, expected_preflight: token },
  }).catch(error => {
    throw pathCheckError(error, locale) ?? cleanupError(error, locale);
  });
  const preview = await run(null);
  if (!current() || preview.cancelled) return null;
  const token = preview.preflight_token;
  if (!preview.dry_run || !token || preview.track_mode !== scope.track_mode ||
      ("plan" in scope && preview.approval_hash !== scope.approval_hash)) {
    throw new Error(t("未能核实清理范围，请重新检查。", "Could not verify the cleanup scope. Check again."));
  }
  if (!preview.total_moved_items) {
    throw new Error(t("没有可处理的项目。请检查文件占用或保留设置。", "Nothing eligible. Check in-use files and exclusions."));
  }
  const permanent = scope.track_mode === "permanent_delete";
  const action = {
    permanent_delete: t("永久删除", "Delete permanently"),
    recycle_bin: t("移入回收站", "Move to Recycle Bin"),
    same_volume: t("移入同盘隔离区", "Move to same-drive vault"),
    cross_volume: t(`隔离到 ${scope.cross_vault_drive}`, `Quarantine on ${scope.cross_vault_drive}`),
  }[scope.track_mode];
  const count = preview.total_moved_items;
  const bytes = formatBytes(preview.total_bytes_processed);
  const skipped = preview.total_skipped_items;
  const same = scope.track_mode === "same_volume" || scope.track_mode === "recycle_bin";
  const estimates = preview.space_estimate ?? [];
  const gain = same ? t("原盘即时释放 0 B，清空前仍占用空间。", "0 B immediately. Files still occupy space until emptied.")
    : estimates.map(row => {
        const shared = row.shared_bytes ? t(`，另有 ${formatBytes(row.shared_bytes)} 仍被共享`, `, ${formatBytes(row.shared_bytes)} still shared`) : "";
        const unknown = row.unknown_files ? t(`，${row.unknown_files} 个文件待核实`, `, ${row.unknown_files} unverified`) : "";
        return t(`${row.root} 预计增加 ${formatBytes(row.immediate_bytes)}`, `${row.root} estimated gain ${formatBytes(row.immediate_bytes)}`) + shared + unknown;
      }).join(" · ") || t("原盘收益待核实", "Source gain unknown");
  const cost = scope.track_mode === "cross_volume"
    ? t(` 目标盘需容纳约 ${bytes}，全机空闲量未必增加。还原时需两盘可用且原盘空间足够。`,
        ` Destination needs about ${bytes}. Total free space may not increase. Restore requires both drives and enough source space.`)
    : "";
  const exclusion = excludedCount > 0
    ? t(`已从原清单排除 ${excludedCount} 个路径。`, `Excluded ${excludedCount} path(s) from the original list. `)
    : "";
  const accepted = await requestConfirm({
    title: permanent ? t("确认永久删除", "Confirm permanent deletion") : t("核对处理范围", "Review cleanup"),
    message: exclusion + t(`本次将处理 ${count} 项（${bytes}）。`, `Process ${count} item(s) (${bytes}). `) +
      (skipped ? t(`跳过 ${skipped} 项。`, `Skipping ${skipped} item(s). `) : "") + gain + cost,
    detail: "pairs" in scope && scope.pairs.length === 1
      ? t("保留 ", "Keep ") + scope.pairs[0].keep_path
      : preview.details.filter(item => item.moved_items > 0).map(item => item.path).join(" · "),
    warning: permanent
      ? t("文件不会进入回收站或隔离区，删除后无法还原。", "Bypasses the Recycle Bin and vault. This cannot be undone.")
      : "pairs" in scope
        ? t("请确认保留位置。移走聊天附件后，原消息可能无法再打开文件。", "Check the copy you are keeping. Chat links to moved files may stop working.")
        : undefined,
    confirmText: action,
    cancelText: t("取消", "Cancel"),
    tone: permanent ? "danger" : "primary",
    icon: permanent ? "trash" : "shield",
  });
  if (!accepted || !current()) return null;
  onExecute();
  return run(token);
}
