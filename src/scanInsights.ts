import type { CandidateMatch, DirNode, ScanSnapshot } from "./types";

export function normalizePath(path: string): string {
  return path.trim().replace(/^\\\\\?\\/, "").replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
}

export function containsPath(root: string, path: string): boolean {
  const parent = normalizePath(root);
  const child = normalizePath(path);
  return Boolean(parent) && (child === parent || child.startsWith(parent + "\\"));
}

const MIB = 1024 * 1024;

function usableFolder(node: DirNode): boolean {
  return node.ondisk_bytes > 0 && !node.is_reparse_point && !node.access_denied
    && node.cloud_only_files === 0 && node.risk_hint !== "L0" && node.risk_hint !== "L1"
    && node.category_hint !== "cloud_sync" && node.category_hint !== "ms365_accounts";
}

export type FolderSignal = "cache" | "logs" | "crash_reports";
export interface ObservedCleanupFolder {
  node: DirNode;
  signal: FolderSignal;
}

const folderSignals: Readonly<Record<string, FolderSignal>> = {
  cache: "cache", caches: "cache", cache_data: "cache", "code cache": "cache",
  gpucache: "cache", shadercache: "cache", "shader cache": "cache", diskcache: "cache",
  logs: "logs", log: "logs", crashreports: "crash_reports", crashdumps: "crash_reports",
};

export function observedCleanupFolders(
  snapshot: ScanSnapshot | null,
  ruleMatches: CandidateMatch[],
  isSystemDrive?: boolean,
): ObservedCleanupFolder[] {
  const managed = ruleMatches.flatMap((match) => match.matched_paths).map(normalizePath);
  const hits: ObservedCleanupFolder[] = [];
  const rootNorm = snapshot ? normalizePath(snapshot.root_path) : "";
  const sysDrive = isSystemDrive ?? rootNorm.startsWith("c:");
  for (const node of snapshot?.dirs ?? []) {
    const signal = folderSignals[node.name.toLowerCase()];
    if (!signal || !usableFolder(node) || node.ondisk_bytes < 10 * MIB) continue;
    const path = normalizePath(node.path);
    const inAppData = /^[a-z]:\\users\\[^\\]+\\appdata\\(?:local|roaming|locallow)\\/.test(path);
    const inUserDotDir = /^[a-z]:\\users\\[^\\]+\\\.[^\\]+\\/.test(path);
    const parts = path.split("\\").slice(1);
    const allowedLocation = sysDrive
      ? (inAppData || inUserDotDir)
      : (inAppData || inUserDotDir || (parts.length >= 2 && parts.length <= 6));
    if (!allowedLocation) continue;
    if (/(?:^|\\)(?:windows(?:\.old)?|program files(?: \(x86\))?|windowsapps|system volume information|recovery|\$recycle\.bin|\.git|node_modules|\.rustup|\.cleandiskvault|packages|programs|credentials|microsoft|plugins|worktrees|skills|binaries|onedrive(?: - .*)?|cyvera|palo alto networks|crowdstrike|sentinelone|sophos|carbon black|trellix)(?:\\|$)/.test(path)) continue;
    if (/\\resources\\app(?:\\|$)/.test(path)) continue;
    if (managed.some((root) => containsPath(root, path) || containsPath(path, root))) continue;
    hits.push({ node, signal });
  }
  hits.sort((a, b) => b.node.ondisk_bytes - a.node.ondisk_bytes);
  const result: ObservedCleanupFolder[] = [];
  for (const hit of hits) {
    if (result.some(({ node }) => containsPath(node.path, hit.node.path) || containsPath(hit.node.path, node.path))) continue;
    result.push(hit);
    if (result.length === 12) break;
  }
  return result;
}

export function relocationCandidates(snapshot: ScanSnapshot | null): DirNode[] {
  if (!snapshot) return [];
  const selected: DirNode[] = [];
  const directories = snapshot.dirs.filter((node) => {
    if (!usableFolder(node) || node.ondisk_bytes < 256 * MIB) return false;
    const parts = normalizePath(node.path).split("\\").slice(1);
    if (parts.some((part) => /^(?:windows(?:\.old)?|program files(?: \(x86\))?|programdata|windowsapps|system volume information|recovery|\$recycle\.bin|\.cleandiskvault|packages|onedrive(?: - .*)?)$/.test(part))) return false;
    if (parts[0] === "users") {
      if (parts.length < 3) return false;
      if (parts[2] === "appdata") {
        return ["local", "roaming", "locallow"].includes(parts[3]) && parts.length === 5
          && !["microsoft", "programs", "temp"].includes(parts[4]);
      }
      return parts.length <= 4;
    }
    return parts.length >= 1 && parts.length <= 3;
  }).sort((a, b) => b.ondisk_bytes - a.ondisk_bytes);
  for (const node of directories) {
    if (selected.some((other) => containsPath(other.path, node.path))) continue;
    selected.push(node);
    if (selected.length === 12) break;
  }
  return selected;
}

export type StorageCategoryId = "system" | "apps" | "user_files" | "cache_temp" | "other";

export interface StorageCategorySummary {
  id: StorageCategoryId;
  labelZh: string;
  labelEn: string;
  ondisk_bytes: number;
  file_count: number;
}

const STORAGE_CATEGORY_META: Record<StorageCategoryId, { zh: string; en: string }> = {
  system: { zh: "系统文件", en: "System" },
  apps: { zh: "应用程序", en: "Applications" },
  user_files: { zh: "用户文件", en: "User files" },
  cache_temp: { zh: "临时与缓存", en: "Temp & cache" },
  other: { zh: "其他文件", en: "Other" },
};

const SYSTEM_TOP_DIRS = new Set([
  "windows",
  "windows.old",
  "$windows.~bt",
  "$windows.~ws",
  "system volume information",
  "recovery",
  "boot",
  "efi",
  "perflogs",
  "msocache",
  "config.msi",
]);

const APP_TOP_DIRS = new Set([
  "program files",
  "program files (x86)",
  "programdata",
  "windowsapps",
  "software",
  "apps",
  "applications",
  "programs",
  "tools",
  "games",
  "steam",
  "steamlibrary",
  "epic games",
  "xboxgames",
  "riot games",
]);

const USER_LIBRARY_DIRS = new Set([
  "desktop",
  "documents",
  "downloads",
  "pictures",
  "photos",
  "videos",
  "movies",
  "music",
  "favorites",
  "contacts",
  "links",
  "saved games",
  "3d objects",
  "dropbox",
  "google drive",
  "baidunetdisk",
  "nextcloud",
  "wechat files",
  "xwechat_files",
  "tencent files",
]);

const USER_TOP_DIRS = new Set([
  "documents",
  "downloads",
  "desktop",
  "pictures",
  "photos",
  "videos",
  "movies",
  "music",
  "media",
  "backup",
  "backups",
]);

const CACHE_LEAF_DIRS = new Set([
  "temp",
  "tmp",
  "cache",
  "caches",
  "cache_data",
  "code cache",
  "gpucache",
  "shadercache",
  "shader cache",
  "diskcache",
  "dawncache",
  "d3dscache",
  "inetcache",
  "webcache",
  "crashdumps",
  "crashreports",
  "logs",
  "log",
  "npm-cache",
  "pnpm-store",
  ".pnpm-store",
]);

function classifyStorageDir(rawPath: string, inherited: StorageCategoryId): StorageCategoryId {
  const norm = normalizePath(rawPath);
  const tail = norm.length >= 2 && norm[1] === ":" ? norm.slice(2) : norm;
  const parts = tail.split("\\").filter(Boolean);
  if (!parts.length) return inherited;

  const p0 = parts[0];
  const p1 = parts[1] ?? "";
  const p2 = parts[2] ?? "";
  const p3 = parts[3] ?? "";
  const p4 = parts[4] ?? "";
  const leaf = parts[parts.length - 1];

  // Temp & cache locations
  if (p0 === "swsetup" || p0 === "temp" || p0 === "tmp" || p0 === "$recycle.bin") {
    return "cache_temp";
  }
  if (
    p0 === "windows" &&
    (p1 === "temp" ||
      (p1 === "softwaredistribution" && p2 === "download") ||
      p1 === "logs" ||
      p1 === "minidump" ||
      p1 === "livekernelreports")
  ) {
    return "cache_temp";
  }
  if (
    p0 === "users" &&
    p2 === "appdata" &&
    p3 === "local" &&
    (p4 === "temp" || p4 === "crashdumps" || p4 === "d3dscache" || p4 === "package cache")
  ) {
    return "cache_temp";
  }
  if (
    p0 !== "windows" &&
    (CACHE_LEAF_DIRS.has(leaf) ||
      tail.includes("\\pip\\cache") ||
      tail.includes("\\uv\\cache") ||
      tail.includes("\\.nuget\\packages") ||
      tail.includes("\\.gradle\\caches") ||
      tail.includes("\\.cargo\\registry") ||
      tail.includes("\\nvidia corporation\\installer2"))
  ) {
    return "cache_temp";
  }

  // System files
  if (SYSTEM_TOP_DIRS.has(p0)) {
    return "system";
  }
  if (
    p0 === "programdata" &&
    p1 === "microsoft" &&
    (p2 === "windows" || p2 === "windows defender")
  ) {
    return "system";
  }
  if (
    p0 === "program files" &&
    (p1 === "windows defender" || p1 === "windows security" || p1 === "windows nt")
  ) {
    return "system";
  }

  // Applications & app data
  if (APP_TOP_DIRS.has(p0)) {
    return "apps";
  }
  if (p0 === "users" && p2 === "appdata") {
    return "apps";
  }
  if (p0 === "users" && p2.startsWith(".")) {
    return "apps";
  }

  // User personal files & cloud drives
  if (
    p0 === "users" &&
    p2 &&
    (USER_LIBRARY_DIRS.has(p2) || p2.startsWith("onedrive") || p2.startsWith("icloud"))
  ) {
    return "user_files";
  }
  if (USER_TOP_DIRS.has(p0) || p0.startsWith("onedrive") || p0.startsWith("icloud")) {
    return "user_files";
  }

  return inherited;
}

/**
 * Partitions a drive snapshot into standard non-overlapping storage categories
 * (System / Applications / User files / Temp & cache / Other) without double-counting.
 */
export function summarizeStorageCategories(snapshot: ScanSnapshot | null): StorageCategorySummary[] {
  if (!snapshot) return [];
  const totals: Record<StorageCategoryId, { bytes: number; files: number }> = {
    system: { bytes: 0, files: 0 },
    apps: { bytes: 0, files: 0 },
    user_files: { bytes: 0, files: 0 },
    cache_temp: { bytes: 0, files: 0 },
    other: { bytes: 0, files: 0 },
  };

  const rootKey = normalizePath(snapshot.root_path);
  const childrenByParent = new Map<string, DirNode[]>();
  for (const node of snapshot.dirs) {
    if (!node.parent_path) continue;
    const parentKey = normalizePath(node.parent_path);
    const list = childrenByParent.get(parentKey);
    if (list) list.push(node);
    else childrenByParent.set(parentKey, [node]);
  }

  const topNodes = (childrenByParent.get(rootKey) ?? []).filter(
    (n) => !n.access_denied && !n.is_reparse_point && n.ondisk_bytes > 0
  );

  if (topNodes.length > 0) {
    const visited = new Set<string>();
    const visit = (node: DirNode, inherited: StorageCategoryId) => {
      const key = normalizePath(node.path);
      if (visited.has(key)) return;
      visited.add(key);

      const cat = classifyStorageDir(node.path, inherited);
      const children = (childrenByParent.get(key) ?? []).filter(
        (c) => !c.access_denied && !c.is_reparse_point && c.ondisk_bytes > 0
      );
      let childBytes = 0;
      let childFiles = 0;
      for (const child of children) {
        childBytes += child.ondisk_bytes;
        childFiles += child.file_count;
      }
      totals[cat].bytes += Math.max(0, node.ondisk_bytes - childBytes);
      totals[cat].files += Math.max(0, node.file_count - childFiles);
      for (const child of children) {
        visit(child, cat);
      }
    };

    let topSum = 0;
    let topFiles = 0;
    for (const node of topNodes) {
      topSum += node.ondisk_bytes;
      topFiles += node.file_count;
      visit(node, "other");
    }
    const directRootBytes = Math.max(0, snapshot.accounting.measured_ondisk_bytes - topSum);
    const directRootFiles = Math.max(0, snapshot.total_files - topFiles);
    if (directRootBytes > 0) {
      const isSys = snapshot.volume?.is_system_drive ?? rootKey.startsWith("c:");
      const rootBucket: StorageCategoryId = isSys ? "system" : "other";
      totals[rootBucket].bytes += directRootBytes;
      totals[rootBucket].files += directRootFiles;
    }
  } else {
    for (const item of snapshot.categories) {
      if (item.ondisk_bytes <= 0) continue;
      let bucket: StorageCategoryId = "other";
      switch (item.category) {
        case "system_core":
        case "windows_update":
          bucket = "system";
          break;
        case "desktop_app":
        case "ai_agent":
        case "dev_toolchain":
        case "ms365_accounts":
          bucket = "apps";
          break;
        case "cloud_sync":
          bucket = "user_files";
          break;
        case "system_temp":
        case "browser_cache":
          bucket = "cache_temp";
          break;
        default:
          bucket = "other";
      }
      totals[bucket].bytes += item.ondisk_bytes;
      totals[bucket].files += item.file_count;
    }
  }

  return (Object.keys(totals) as StorageCategoryId[])
    .filter((id) => totals[id].bytes > 0)
    .map((id) => ({
      id,
      labelZh: STORAGE_CATEGORY_META[id].zh,
      labelEn: STORAGE_CATEGORY_META[id].en,
      ondisk_bytes: totals[id].bytes,
      file_count: totals[id].files,
    }))
    .sort((a, b) => {
      if (a.id === "other" && b.id !== "other") return 1;
      if (b.id === "other" && a.id !== "other") return -1;
      return b.ondisk_bytes - a.ondisk_bytes;
    });
}
