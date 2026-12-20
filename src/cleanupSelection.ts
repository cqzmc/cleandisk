import { containsPath, normalizePath } from "./scanInsights";
import type { CandidateMatch, PlanEvaluationResponse } from "./types";

export function cleanupPathKey(ruleId: string, path: string): string {
  return ruleId + "\0" + normalizePath(path);
}

export function overlapsCleanupPath(a: string, b: string): boolean {
  return containsPath(a, b) || containsPath(b, a);
}

// Build once per exclusion change. Each lookup walks the path's ancestors,
// independent of how many other paths are retained or unchecked.
export function cleanupExclusions(paths: string[]) {
  const exact = new Set(paths.map(normalizePath).filter(Boolean));
  const parents = new Set<string>();
  for (let key of exact) {
    while (key.includes("\\")) {
      key = key.slice(0, key.lastIndexOf("\\"));
      parents.add(key);
    }
  }
  const overlaps = (key: string, includeSelf = true) => {
    if (!key || !exact.size) return false;
    if (parents.has(key) || (includeSelf && exact.has(key))) return true;
    while (key.includes("\\")) {
      key = key.slice(0, key.lastIndexOf("\\"));
      if (exact.has(key)) return true;
    }
    return false;
  };
  return { exact, overlaps };
}

export function isCleanupAction(candidate: CandidateMatch): boolean {
  return candidate.action === "quarantine" || candidate.action === "recycle_bin";
}

// A directory estimate can include another rule's children. Keep the
// larger estimate without removing any action from the checked plan.
export function estimatedSelection(entries: { path: string; estimated_bytes: number }[]): number {
  const sizes = new Map<string, number>();
  for (const entry of entries) {
    const path = normalizePath(entry.path);
    sizes.set(path, Math.max(sizes.get(path) ?? 0, entry.estimated_bytes));
  }
  const nested = new Map<string, number>();
  let total = 0;
  for (const key of [...sizes.keys()].sort((a, b) => b.length - a.length)) {
    const bytes = Math.max(sizes.get(key)!, nested.get(key) ?? 0);
    let parent = key;
    while (parent.includes("\\")) {
      parent = parent.slice(0, parent.lastIndexOf("\\"));
      if (sizes.has(parent)) break;
    }
    if (parent !== key && sizes.has(parent)) nested.set(parent, (nested.get(parent) ?? 0) + bytes);
    else total += bytes;
  }
  return total;
}

export function cleanupPathBytes(candidate: CandidateMatch, index: number): number {
  return candidate.matched_path_sizes?.[index] ??
    Math.floor(candidate.eligible_bytes / Math.max(1, candidate.matched_paths.length));
}

export function selectCleanupPaths(
  candidate: CandidateMatch,
  eligible: (path: string) => boolean,
): CandidateMatch | null {
  const matched_paths: string[] = [];
  const matched_path_sizes: number[] = [];
  candidate.matched_paths.forEach((path, index) => {
    if (!eligible(path)) return;
    matched_paths.push(path);
    matched_path_sizes.push(cleanupPathBytes(candidate, index));
  });
  if (!matched_paths.length) return null;
  return {
    ...candidate,
    matched_paths,
    matched_path_sizes,
    eligible_bytes: matched_path_sizes.reduce((sum, bytes) => sum + bytes, 0),
    eligible_files: matched_paths.length === candidate.matched_paths.length ? candidate.eligible_files : 0,
  };
}

export function mergeRefreshedCleanupRules(
  previous: PlanEvaluationResponse,
  refreshed: PlanEvaluationResponse,
  refreshedIds: Set<string>,
): PlanEvaluationResponse {
  const candidates = previous.summary.candidates.filter((candidate) => !refreshedIds.has(candidate.rule_id))
    .concat(refreshed.summary.candidates)
    .sort((left, right) => right.eligible_bytes - left.eligible_bytes || left.rule_id.localeCompare(right.rule_id));
  const summary = {
    candidates,
    total_reclaimable_l4_bytes: 0,
    total_reclaimable_l3_bytes: 0,
    total_special_l2_bytes: 0,
    total_os_api_l1_bytes: 0,
  };
  for (const candidate of candidates) {
    if (candidate.tier === "L4" && isCleanupAction(candidate)) summary.total_reclaimable_l4_bytes += candidate.eligible_bytes;
    if (candidate.tier === "L3" && isCleanupAction(candidate)) summary.total_reclaimable_l3_bytes += candidate.eligible_bytes;
    if (candidate.tier === "L2") summary.total_special_l2_bytes += candidate.eligible_bytes;
    if (candidate.tier === "L1") summary.total_os_api_l1_bytes += candidate.eligible_bytes;
  }
  return { ...refreshed, summary };
}
