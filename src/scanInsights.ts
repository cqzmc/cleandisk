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

const wordSet = (s: string) => new Set(s.split("|"));

const SYSTEM_TOP_DIRS = wordSet(
  "windows|windows.old|$windows.~bt|$windows.~ws|system volume information|recovery|boot|efi|perflogs|msocache|config.msi"
);

const APP_TOP_DIRS = wordSet(
  "program files|program files (x86)|programdata|windowsapps|software|apps|applications|programs|tools|games|steam|steamlibrary|epic games|xboxgames|riot games"
);

const USER_LIBRARY_DIRS = wordSet(
  "desktop|documents|downloads|pictures|photos|videos|movies|music|favorites|contacts|links|saved games|3d objects|dropbox|google drive|baidunetdisk|nextcloud|wechat files|xwechat_files|tencent files"
);

const USER_TOP_DIRS = wordSet(
  "documents|downloads|desktop|pictures|photos|videos|movies|music|media|backup|backups"
);

const CACHE_LEAF_DIRS = wordSet(
  "temp|tmp|cache|caches|cache_data|code cache|gpucache|shadercache|shader cache|diskcache|dawncache|d3dscache|inetcache|webcache|crashdumps|crashreports|logs|log|npm-cache|pnpm-store|.pnpm-store"
);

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

const DYNAMIC_APP_TITLE_RULES = wordSet(
  "enterprise-patch-download-caches|cursor-sandbox-cache|cursor-ide-caches|cursor-snapshots|windsurf-trae-caches|claude-code-caches|claude-code-plugins-store|claude-desktop-caches|ai-cli-assistant-caches|codex-stale-runtimes|codex-visualizations-relocate|codex-sessions-relocate|workbuddy-caches|electron-updater-residue|ai-sandbox-vm-bundles|ai-webview-and-tool-caches|local-llm-models-relocate|custom-cache-locations-audit|dev-python-uv-pip|dev-node-package-caches|dev-jvm-nuget-go-caches|dev-compiler-cli-caches|chat-apps-in-app-only|comm-collaboration-caches|knowledge-design-apps-caches|media-gaming-launcher-caches|ms-office-webview-powertoys-caches|legacy-chromium-browser-caches|china-docs-media-caches|generic-ai-appdata-audit"
);

const KNOWN_APP_DISPLAY_NAMES: Readonly<Record<string, string | readonly [string, string]>> = {
  cursor: "Cursor", "cursor-sandbox-cache": "Cursor",
  code: "VS Code", "code - insiders": "VS Code Insiders",
  windsurf: "Windsurf", trae: "Trae", "trae cn": "Trae", antigravity: "Antigravity",
  ".claude": "Claude Code", claude: "Claude", "claude-3p": "Claude",
  ".codex": "Codex", codex: "Codex", "codex-runtimes": "Codex",
  ".gemini": "Gemini CLI", ".copilot": "Copilot", "github-copilot": "Copilot",
  ".qoder": "Qoder", ".qoder-cn": "Qoder", ".qoderwork": "QoderWork",
  ".qwenworkcn": "QwenWork", "qwen-work-cn": "QwenWork", qwenworkcn: "QwenWork",
  qianwen: ["千问", "Qianwen"], ".workbuddy": "WorkBuddy",
  "lm studio": "LM Studio", "lm-studio": "LM Studio", ".lmstudio": "LM Studio",
  cherrystudio: "CherryStudio", chatbox: "Chatbox",
  ollama: "Ollama", ".ollama": "Ollama",
  huggingface: "Hugging Face", modelscope: "ModelScope", whisper: "Whisper",
  torch: "PyTorch", ".insightface": "InsightFace",
  zed: "Zed", warp: "Warp", jan: "Jan", ivanti: "Ivanti",
  googleupdater: "GoogleUpdater", vmware: "VMware", java: "Java",
  "vscode-cpptools": "VS Code C++", espressif: "Espressif", nuitka: "Nuitka",
  ccache: "ccache", sccache: "sccache", clangd: "clangd",
  visualstudio: "Visual Studio", docker: "Docker",
  ".azure": "Azure CLI", ".wrangler": "Wrangler", ".kube": "kubectl",
  uv: "uv", "uv-cache": "uv", pip: "pip", "pip-cache": "pip",
  pypoetry: "Poetry", pdm: "PDM", hatch: "Hatch", ruff: "Ruff", mypy: "mypy",
  ".pytest_cache": "pytest", "pre-commit": "pre-commit",
  "npm-cache": "npm", ".npm": "npm", "pnpm-cache": "pnpm", pnpm: "pnpm", ".pnpm-store": "pnpm",
  yarn: "Yarn", deno: "Deno", esbuild: "esbuild", turbo: "Turbo", prisma: "Prisma",
  cypress: "Cypress", electron: "Electron", "electron-builder": "electron-builder",
  "node-gyp": "node-gyp", puppeteer: "Puppeteer", selenium: "Selenium",
  ".gradle": "Gradle", gradle: "Gradle", ".m2": "Maven", ".ivy2": "Ivy",
  coursier: "Coursier", ".nuget": "NuGet", nuget: "NuGet",
  go: "Go", "go-build": "Go", pub: "Pub", composer: "Composer", vcpkg: "vcpkg", ".cargo": "Cargo",
  msteams: "Teams", teams: "Teams", discord: "Discord", slack: "Slack",
  notion: "Notion", obsidian: "Obsidian", figma: "Figma", postman: "Postman",
  apifox: "Apifox", logseq: "Logseq", typora: "Typora",
  "github desktop": "GitHub Desktop", zoom: "Zoom", steam: "Steam",
  epicgameslauncher: "Epic Games", spotify: "Spotify", office: "Office", powertoys: "PowerToys",
  "360chromex": ["360 极速浏览器", "360ChromeX"],
  tdappdesktop: ["腾讯文档", "Tencent Docs"],
  "yuque-desktop": ["语雀", "Yuque"],
  bilibili: ["B站", "Bilibili"],
  qqmusic: ["QQ 音乐", "QQ Music"],
  adrive: ["阿里云盘", "Aliyun Drive"],
  doubao: ["豆包", "Doubao"],
  xwechat: ["微信", "WeChat"],
  wxwork: ["企业微信", "WeCom"],
  chrome: "Chrome", edge: "Edge", firefox: "Firefox", mozilla: "Firefox",
  hyperframes: "Hyperframes", "chrome-devtools-mcp": "Chrome DevTools MCP",
  chroma: "Chroma", "com.ccswitch.desktop": "CC Switch",
  "com.tencent.yuanbao": ["元宝", "Yuanbao"],
};

const VENDOR_CONTAINER_SEGMENTS = wordSet(
  "microsoft|google|mozilla|oracle|tencent|netease|common files|adobe|sun"
);

function pickKnownApp(key: string, locale: "zh" | "en"): string | null {
  const known = KNOWN_APP_DISPLAY_NAMES[key];
  return known ? (typeof known === "string" ? known : known[locale === "zh" ? 0 : 1]) : null;
}

function friendlyAppToken(raw: string, locale: "zh" | "en"): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  let cleaned = trimmed;
  if (cleaned.toLowerCase().endsWith("-updater")) {
    cleaned = cleaned.slice(0, -"-updater".length).replace(/^@/, "");
    cleaned = cleaned.replace(/-(?:electron|desktop)$/i, "");
  }
  const lower = cleaned.toLowerCase();
  const known = pickKnownApp(lower, locale);
  if (known) return known;

  // Strip Windows Store package publisher suffix (`MSTeams_8wekyb3d8bbwe` -> `MSTeams`)
  if (/^[a-z0-9.\-]+_[a-z0-9]{10,14}$/i.test(cleaned)) {
    const pkgBase = cleaned.split("_")[0].replace(/^[0-9a-f]{6,}\./i, "");
    return pickKnownApp(pkgBase.toLowerCase(), locale) ?? (pkgBase || null);
  }

  // Strip reverse-DNS bundle prefixes (`com.vendor.app` -> `app`)
  if (/^(?:com|io|org|ai|net)\.[a-z0-9_-]+\.[a-z0-9._-]+$/i.test(cleaned)) {
    const parts = cleaned.split(".");
    const tail = parts[parts.length - 1];
    if (tail && tail.length >= 2 && tail.toLowerCase() !== "desktop" && tail.toLowerCase() !== "app") {
      return tail;
    }
    if (parts.length >= 2) return parts[parts.length - 2];
  }

  if (["temp", "cache", "caches", "logs", "log", "default", "user data", "packages", "programdata"].includes(lower)) {
    return null;
  }
  return cleaned.replace(/^\./, "");
}

function inferAppNameFromPath(rawPath: string, locale: "zh" | "en"): string | null {
  const parts = rawPath.replace(/^\\\\\?\\/, "").replace(/\//g, "\\").split("\\").filter(Boolean);
  if (parts.length < 2) return null;
  const lower = parts.map((p) => p.toLowerCase());

  // 1. AppData\{Local,Roaming,LocalLow}\...
  const appDataIdx = lower.indexOf("appdata");
  if (appDataIdx >= 0 && appDataIdx + 2 < parts.length) {
    let segIdx = appDataIdx + 2;
    if (lower[segIdx] === "packages" && segIdx + 1 < parts.length) {
      return friendlyAppToken(parts[segIdx + 1], locale);
    }
    if (lower[segIdx] === "temp" && segIdx + 1 < parts.length) {
      return friendlyAppToken(parts[segIdx + 1], locale);
    }
    if (VENDOR_CONTAINER_SEGMENTS.has(lower[segIdx]) && segIdx + 1 < parts.length) {
      segIdx += 1;
    }
    return friendlyAppToken(parts[segIdx], locale);
  }

  // 2. Program Files / Program Files (x86) / ProgramData
  const pfIdx = lower.findIndex((p) => p === "program files" || p === "program files (x86)" || p === "programdata");
  if (pfIdx >= 0 && pfIdx + 1 < parts.length) {
    let segIdx = pfIdx + 1;
    if (VENDOR_CONTAINER_SEGMENTS.has(lower[segIdx]) && segIdx + 1 < parts.length) {
      segIdx += 1;
    }
    return friendlyAppToken(parts[segIdx], locale);
  }

  // 3. Users\<user>\.cache\<tool> or Users\<user>\.<tool>
  const dotCacheIdx = lower.indexOf(".cache");
  if (dotCacheIdx >= 0 && dotCacheIdx + 1 < parts.length) {
    return friendlyAppToken(parts[dotCacheIdx + 1], locale);
  }
  const usersIdx = lower.indexOf("users");
  if (usersIdx >= 0 && usersIdx + 2 < parts.length && lower[usersIdx + 2].startsWith(".")) {
    return friendlyAppToken(parts[usersIdx + 2], locale);
  }

  // 4. Custom-path package/browser caches anywhere on D:/E: (e.g. D:\Users\...\npm-cache\_cacache)
  for (let i = parts.length - 1; i >= 1; i -= 1) {
    const seg = lower[i];
    if (seg === "_cacache") return "npm";
    if (seg === "cache2" || seg === "entries") {
      if (lower.includes("cache2")) return "Firefox";
    }
    const known = pickKnownApp(seg, locale);
    if (known) return known;
  }
  return null;
}

export function detectMatchedAppNames(
  candidate: Pick<CandidateMatch, "matched_paths" | "matched_path_sizes">,
  locale: "zh" | "en",
): string[] {
  const weights = new Map<string, number>();
  const paths = candidate.matched_paths ?? [];
  const sizes = candidate.matched_path_sizes ?? [];
  for (let i = 0; i < paths.length; i += 1) {
    const app = inferAppNameFromPath(paths[i], locale);
    if (!app) continue;
    const prev = weights.get(app) ?? 0;
    weights.set(app, prev + (sizes[i] ?? 1));
  }
  return [...weights.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([name]) => name);
}

export function formatCandidateDisplayName(
  candidate: Pick<CandidateMatch, "rule_id" | "name_zh" | "name_en" | "matched_paths" | "matched_path_sizes">,
  locale: "zh" | "en",
): string {
  const base = locale === "zh" ? candidate.name_zh : candidate.name_en;
  if (!DYNAMIC_APP_TITLE_RULES.has(candidate.rule_id) || !candidate.matched_paths?.length) {
    return base;
  }
  const baseLower = base.toLowerCase();
  const apps = detectMatchedAppNames(candidate, locale).filter(
    (name) => !baseLower.includes(name.toLowerCase()),
  );
  if (!apps.length) return base;
  const shown = apps.slice(0, 3);
  if (locale === "zh") {
    const suffix = apps.length > 3 ? `${shown.join("、")} 等 ${apps.length} 项` : shown.join("、");
    return `${base}（${suffix}）`;
  }
  const suffix = apps.length > 3 ? `${shown.join(", ")} +${apps.length - 3}` : shown.join(", ");
  return `${base} (${suffix})`;
}
