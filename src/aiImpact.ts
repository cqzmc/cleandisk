import { invoke } from "@tauri-apps/api/core";
import type { CandidateMatch } from "./types";

export interface ObservedFolderAiMeta {
  sanitized_path: string;
  location_kind: string;
  sampled_files: number;
  sampled_size_mib: number;
  truncated: boolean;
  top_extensions: string[];
  newest_age_days?: number;
  oldest_age_days?: number;
  largest_file_mib?: number;
  nested_dir_count: number;
  has_db_files: boolean;
  has_config_or_cred: boolean;
  has_executables: boolean;
  has_user_docs: boolean;
  has_locked_sample: boolean;
}

export type ImpactVerdict =
  | "safe_clean"
  | "clean_with_caution"
  | "use_special_tool"
  | "prefer_keep";

export interface CandidateImpactAssessment {
  id: number;
  verdict: ImpactVerdict;
  impact: string;
  recovery: string;
  recommendation: string;
}

export interface CandidateImpactResult {
  verdict: ImpactVerdict;
  impact: string;
  recovery: string;
  recommendation: string;
  evidenceSummary: string;
  sampledLocked: boolean;
}

export interface CandidateImpactInput {
  key: string;
  rule_id: string;
  name: string;
  description: string;
  tier: string;
  category: string;
  action: string;
  rebuild_cost: string;
  size_bytes: number;
  files: number;
  paths: string[];
  min_age_days?: number | null;
  need_admin?: boolean;
  required_closed_processes?: string[];
}

export function impactVerdictMeta(
  verdict: ImpactVerdict,
  locale: "zh" | "en"
): { label: string; chipClass: string } {
  switch (verdict) {
    case "safe_clean":
      return {
        label: locale === "zh" ? "可清理" : "Safe",
        chipClass: "hw-chip hw-chip-ok",
      };
    case "use_special_tool":
      return {
        label: locale === "zh" ? "专项处理" : "Guided",
        chipClass: "hw-chip hw-chip-info",
      };
    case "prefer_keep":
      return {
        label: locale === "zh" ? "建议保留" : "Keep",
        chipClass: "hw-chip hw-chip-danger",
      };
    default:
      return {
        label: locale === "zh" ? "谨慎清理" : "Caution",
        chipClass: "hw-chip hw-chip-warn",
      };
  }
}

export function candidateToImpactInput(
  c: CandidateMatch,
  displayName: string,
  locale: "zh" | "en"
): CandidateImpactInput {
  // Order matched paths largest-first so local telemetry always samples the heaviest files/dirs.
  const orderedPaths =
    c.matched_path_sizes && c.matched_path_sizes.length === c.matched_paths.length
      ? c.matched_paths
          .map((path, idx) => ({ path, bytes: c.matched_path_sizes![idx] ?? 0 }))
          .sort((a, b) => b.bytes - a.bytes)
          .map((entry) => entry.path)
      : c.matched_paths;
  return {
    key: c.rule_id,
    rule_id: c.rule_id,
    name: displayName,
    description: locale === "zh" ? c.description_zh : c.description_en,
    tier: c.tier,
    category: c.category,
    action: c.action,
    rebuild_cost: c.rebuild_cost,
    size_bytes: c.eligible_bytes,
    files: c.eligible_files,
    paths: orderedPaths,
    min_age_days: c.min_age_days,
    need_admin: c.need_admin,
    required_closed_processes: c.required_closed_processes ?? [],
  };
}

function summarizeSampleMetas(
  metas: ObservedFolderAiMeta[],
  locale: "zh" | "en"
): { summary: string; locked: boolean } {
  if (!metas.length) return { summary: "", locked: false };
  const extBag: string[] = [];
  let minAge: number | null = null;
  let locked = false;
  for (const m of metas) {
    for (const ext of m.top_extensions) {
      if (extBag.length < 3 && !extBag.includes(ext)) extBag.push(ext);
    }
    if (typeof m.newest_age_days === "number") {
      minAge = minAge === null ? m.newest_age_days : Math.min(minAge, m.newest_age_days);
    }
    if (m.has_locked_sample) locked = true;
  }
  const parts: string[] = [];
  if (extBag.length) parts.push(extBag.slice(0, 2).join(" · "));
  if (minAge !== null) {
    parts.push(
      minAge === 0
        ? locale === "zh"
          ? "今日活跃写入"
          : "Active today"
        : locale === "zh"
          ? `最近 ${minAge} 天修改`
          : `Modified ${minAge}d ago`
    );
  }
  if (locked) {
    parts.push(locale === "zh" ? "检测到占用文件" : "Locked file detected");
  }
  return { summary: parts.join(" · "), locked };
}

export interface ImpactBatchProgress {
  completed: number;
  total: number;
  batchIndex: number;
  batchCount: number;
  partialResults?: Record<string, CandidateImpactResult>;
  completedKeys?: string[];
}

export function summarizeImpactToast(
  results: Record<string, CandidateImpactResult>,
  locale: "zh" | "en",
  options?: { single?: boolean; aborted?: boolean }
): string {
  const entries = Object.values(results);
  const count = entries.length;
  if (options?.aborted) {
    return locale === "zh"
      ? `已停止评估（已完成 ${count} 项）`
      : `Assessment stopped (${count} done)`;
  }
  if (!count) {
    return locale === "zh"
      ? "未返回评估结果，请重试"
      : "No assessment returned; retry";
  }
  if (options?.single && count === 1) {
    const label = impactVerdictMeta(entries[0].verdict, locale).label;
    return locale === "zh" ? `评估完成 · ${label}` : `Assessed · ${label}`;
  }
  const tally: Record<ImpactVerdict, number> = {
    safe_clean: 0,
    clean_with_caution: 0,
    use_special_tool: 0,
    prefer_keep: 0,
  };
  for (const item of entries) {
    tally[item.verdict] += 1;
  }
  const parts: string[] = [];
  if (tally.safe_clean) {
    parts.push(locale === "zh" ? `可清理 ${tally.safe_clean}` : `${tally.safe_clean} safe`);
  }
  if (tally.clean_with_caution) {
    parts.push(locale === "zh" ? `谨慎清理 ${tally.clean_with_caution}` : `${tally.clean_with_caution} caution`);
  }
  if (tally.use_special_tool) {
    parts.push(locale === "zh" ? `专项处理 ${tally.use_special_tool}` : `${tally.use_special_tool} guided`);
  }
  if (tally.prefer_keep) {
    parts.push(locale === "zh" ? `建议保留 ${tally.prefer_keep}` : `${tally.prefer_keep} keep`);
  }
  const summary = parts.join("，");
  return locale === "zh"
    ? `风险评估完成（${count} 项）：${summary}`
    : `Risk check done (${count}): ${parts.join(", ")}`;
}

export async function assessCandidatesWithAi(
  inputs: CandidateImpactInput[],
  config: {
    endpoint: string;
    model: string;
    apiKey: string;
    locale: "zh" | "en";
    signal?: AbortSignal;
    onProgress?: (progress: ImpactBatchProgress) => void;
  }
): Promise<Record<string, CandidateImpactResult>> {
  if (!inputs.length) return {};

  // Prioritize heaviest items first and cover all candidates in compact 4-item batches.
  const ordered = [...inputs].sort((a, b) => b.size_bytes - a.size_bytes);
  const CHUNK_SIZE = 4;
  const batchCount = Math.ceil(ordered.length / CHUNK_SIZE);
  const out: Record<string, CandidateImpactResult> = {};
  let completed = 0;

  for (let offset = 0, batchIdx = 0; offset < ordered.length; offset += CHUNK_SIZE, batchIdx += 1) {
    if (config.signal?.aborted) break;
    const batch = ordered.slice(offset, offset + CHUNK_SIZE);
    config.onProgress?.({
      completed,
      total: ordered.length,
      batchIndex: batchIdx + 1,
      batchCount,
    });
    const perItemCap = batch.length <= 2 ? 3 : 2;
    const probePaths: string[] = [];
    const itemPathRanges: Array<{ start: number; len: number }> = [];
    for (const item of batch) {
      const start = probePaths.length;
      const take = Math.min(perItemCap, item.paths.length, Math.max(0, 12 - probePaths.length));
      for (let i = 0; i < take; i++) {
        probePaths.push(item.paths[i]);
      }
      itemPathRanges.push({ start, len: take });
    }

    let probedMetas: ObservedFolderAiMeta[] = [];
    if (probePaths.length) {
      try {
        probedMetas = await invoke<ObservedFolderAiMeta[]>("inspect_observed_folders_metadata", {
          paths: probePaths,
        });
      } catch {
        probedMetas = [];
      }
    }
    if (config.signal?.aborted) break;

    const samplesPerItem = itemPathRanges.map(({ start, len }) =>
      probedMetas.length === probePaths.length ? probedMetas.slice(start, start + len) : []
    );

    const rawResults = await invoke<
      Array<{
        id: number;
        verdict?: string;
        impact: string;
        recovery: string;
        recommendation: string;
      }>
    >("assess_cleanup_candidates", {
      request: {
        endpoint: config.endpoint.trim(),
        model: config.model.trim(),
        api_key: config.apiKey.trim(),
        language: config.locale,
        items: batch.map((item, id) => ({
          id,
          rule_id: item.rule_id,
          name: item.name,
          description: item.description,
          tier: item.tier,
          category: item.category,
          action: item.action,
          rebuild_cost: item.rebuild_cost,
          size_mib: Math.max(1, Math.round(item.size_bytes / 1048576)),
          files: item.files,
          dir_count: item.paths.length,
          min_age_days: item.min_age_days ?? null,
          need_admin: Boolean(item.need_admin),
          required_closed_processes: item.required_closed_processes ?? [],
          sample_folders: samplesPerItem[id] ?? [],
        })),
      },
    });

    const batchOut: Record<string, CandidateImpactResult> = {};
    for (const entry of rawResults) {
      const item = batch[entry.id];
      if (!item) continue;
      const verdict: ImpactVerdict =
        entry.verdict === "safe_clean" ||
        entry.verdict === "use_special_tool" ||
        entry.verdict === "prefer_keep"
          ? entry.verdict
          : "clean_with_caution";
      const { summary, locked } = summarizeSampleMetas(samplesPerItem[entry.id] ?? [], config.locale);
      const parsed: CandidateImpactResult = {
        verdict,
        impact: entry.impact,
        recovery: entry.recovery,
        recommendation: entry.recommendation,
        evidenceSummary: summary,
        sampledLocked: locked,
      };
      out[item.key] = parsed;
      batchOut[item.key] = parsed;
    }
    completed += batch.length;
    config.onProgress?.({
      completed,
      total: ordered.length,
      batchIndex: batchIdx + 1,
      batchCount,
      partialResults: batchOut,
      completedKeys: batch.map((item) => item.key),
    });
  }
  return out;
}
