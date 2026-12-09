import { containsPath, normalizePath } from "./scanInsights";
import type { CandidateMatch } from "./types";

export function cleanupPathKey(ruleId: string, path: string): string {
  return ruleId + "\0" + normalizePath(path);
}

export function overlapsCleanupPath(a: string, b: string): boolean {
  return containsPath(a, b) || containsPath(b, a);
}

export function isCleanupAction(candidate: CandidateMatch): boolean {
  return candidate.action === "quarantine" || candidate.action === "recycle_bin";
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
