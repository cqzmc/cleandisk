import { ref } from "vue";
import type { AiModelInfo, ModelThinkingCapability } from "./types";

export interface CachedModelsEntry {
  apiVersion: string;
  resolvedBaseUrl: string;
  totalFetched: number;
  filteredOut: number;
  fetchedAt: string;
  models: AiModelInfo[];
}

export const AI_MODEL_CACHE_KEY = "cleandisk.ai.modelCache.v2";
const AI_THINKING_CACHE_KEY = "cleandisk.ai.thinkingCache.v1";
const AI_THINKING_CHOICE_KEY = "cleandisk.ai.thinkingChoice.v1";

export function normalizeEndpointKey(raw: string): string {
  return raw.trim().replace(/\/+$/, "").toLowerCase();
}

export function thinkingCacheKey(endpoint: string, model: string): string {
  return `${normalizeEndpointKey(endpoint)}::${model.trim().toLowerCase()}`;
}

function readJsonStorage<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

try {
  localStorage.removeItem("cleandisk.ai.modelCache.v1");
} catch {}

export const aiModelCache = ref<Record<string, CachedModelsEntry>>(
  readJsonStorage<Record<string, CachedModelsEntry>>(AI_MODEL_CACHE_KEY, {})
);

export function updateAiModelCache(next: Record<string, CachedModelsEntry>) {
  aiModelCache.value = next;
  try {
    localStorage.setItem(AI_MODEL_CACHE_KEY, JSON.stringify(next));
  } catch {}
}

export const aiThinkingCache = ref<Record<string, ModelThinkingCapability>>(
  readJsonStorage<Record<string, ModelThinkingCapability>>(AI_THINKING_CACHE_KEY, {})
);

export function setProbedThinkingCapability(
  endpoint: string,
  model: string,
  cap: ModelThinkingCapability
) {
  const key = thinkingCacheKey(endpoint, model);
  const next = { ...aiThinkingCache.value, [key]: cap };
  aiThinkingCache.value = next;
  try {
    localStorage.setItem(AI_THINKING_CACHE_KEY, JSON.stringify(next));
  } catch {}
}

export const aiThinkingChoices = ref<Record<string, string>>(
  readJsonStorage<Record<string, string>>(AI_THINKING_CHOICE_KEY, {})
);

export function setThinkingChoice(endpoint: string, model: string, level: string) {
  const key = thinkingCacheKey(endpoint, model);
  const next = { ...aiThinkingChoices.value };
  if (!level || level === "auto") delete next[key];
  else next[key] = level;
  aiThinkingChoices.value = next;
  try {
    localStorage.setItem(AI_THINKING_CHOICE_KEY, JSON.stringify(next));
  } catch {}
}

export type AiWorkspaceScope =
  | "disk_analysis"
  | "smart_cleanup"
  | "app_uninstall"
  | "specialists"
  | "duplicates"
  | "android_storage"
  | "migration"
  | "processes"
  | "startup"
  | "device";

export type AiRiskLevel = "low" | "medium" | "high" | "info";

export interface AiContextMetric {
  key: string;
  value: string;
}

/** Strictly anonymized item transmitted to the AI model (never contains paths or usernames). */
export interface AiContextItem {
  id: number;
  label: string;
  category: string;
  size_mib?: number;
  delta_mib?: number;
  count?: number;
  age_days?: number;
  risk_tag?: string;
  detail?: string;
}

/** Local-only presentation metadata kept strictly in browser memory to map `finding.id` back to UI elements. */
export interface AiLocalItemMeta {
  title: string;
  subtitle?: string;
  /** Optional local filesystem path for right-click "File location" or "Locate" (NEVER sent to AI). */
  localPath?: string;
  /** Optional right-aligned metric badge (e.g. "31.9 GB" / "12.4%"). */
  metricText?: string;
}

export interface AiPageContext {
  scope: AiWorkspaceScope;
  scopeTitleZh: string;
  scopeTitleEn: string;
  scopeHintZh: string;
  scopeHintEn: string;
  emptyHintZh: string;
  emptyHintEn: string;
  quickPromptsZh: string[];
  quickPromptsEn: string[];
  /** Stable fingerprint used to cache/reuse prior AI responses for unchanged context. */
  fingerprint: string;
  summaryMetrics: AiContextMetric[];
  items: AiContextItem[];
  localMeta: Record<number, AiLocalItemMeta>;
}

export interface AiItemFinding {
  id: number;
  risk: AiRiskLevel;
  advice: string;
  verify_step: string;
}

export interface WorkspaceAiResponse {
  summary: string;
  priority_tip: string;
  items: AiItemFinding[];
  applied_thinking_level?: string | null;
  thinking_fallback?: boolean;
}

export interface CachedAiResult {
  fingerprint: string;
  model: string;
  thinkingLevel?: string | null;
  question: string;
  generatedAt: number;
  response: WorkspaceAiResponse;
}

export interface PartialPanelAiState {
  fingerprint: string;
  summaryMetrics: AiContextMetric[];
  items: AiContextItem[];
  localMeta: Record<number, AiLocalItemMeta>;
}

// Reactive panel context snapshots published by child workspaces (strictly anonymized payloads).
export const aiSystemSubTab = ref<"processes" | "startup" | "device">("processes");
export const aiAppsState = ref<PartialPanelAiState | null>(null);
export const aiSpecialistsState = ref<PartialPanelAiState | null>(null);
export const aiDuplicatesByDrive = ref<Record<string, PartialPanelAiState | null>>({});
export const aiMigrationState = ref<PartialPanelAiState | null>(null);
export const aiProcessesState = ref<PartialPanelAiState | null>(null);
export const aiStartupState = ref<PartialPanelAiState | null>(null);
export const aiDeviceState = ref<PartialPanelAiState | null>(null);
export const aiAndroidStorageState = ref<PartialPanelAiState | null>(null);
export const androidLocateHandler = ref<((fileKey: string) => void) | null>(null);

// In-memory result cache keyed by `${scope}:${driveKey}`
export const aiResultCache = ref<Record<string, CachedAiResult>>({});

export function setAiCachedResult(cacheKey: string, entry: CachedAiResult | null) {
  const next = { ...aiResultCache.value };
  if (entry) next[cacheKey] = entry;
  else delete next[cacheKey];
  aiResultCache.value = next;
}

export function setDuplicatesAiState(driveKey: string, state: PartialPanelAiState | null) {
  aiDuplicatesByDrive.value = { ...aiDuplicatesByDrive.value, [driveKey]: state };
}

export function toMiB(bytes: number): number {
  return Math.max(0, Math.round(bytes / (1024 * 1024)));
}

export function toSignedMiB(bytes: number): number {
  return Math.round(bytes / (1024 * 1024));
}

export function fileExtensionLabel(nameOrPath: string, locale: "zh" | "en" = "zh"): string {
  const clean = nameOrPath.trim().replace(/[\\/]+$/, "");
  const slash = Math.max(clean.lastIndexOf("\\"), clean.lastIndexOf("/"));
  const base = slash >= 0 ? clean.slice(slash + 1) : clean;
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return locale === "zh" ? "无扩展名" : "no-ext";
  const ext = base.slice(dot).toLowerCase();
  return ext.length <= 16 ? ext : locale === "zh" ? "其他扩展名" : "other-ext";
}

/** Classifies a folder by its generic technical role only — never exposes personal folder names. */
export function genericFolderRole(folderName: string, locale: "zh" | "en"): string {
  const low = folderName.trim().toLowerCase();
  if (/^(cache|caches|gpucache|code cache|shadercache|dawncache|blob_storage)$/.test(low)) {
    return locale === "zh" ? "缓存目录" : "Cache folder";
  }
  if (/^(log|logs)$/.test(low)) return locale === "zh" ? "日志目录" : "Logs folder";
  if (/^(temp|tmp)$/.test(low)) return locale === "zh" ? "临时目录" : "Temp folder";
  if (/^(node_modules|target|dist|build|\.gradle|\.nuget|\.cargo|\.venv|venv|__pycache__)$/.test(low)) {
    return locale === "zh" ? "开发构建/依赖目录" : "Dev build/deps";
  }
  if (/^(downloads|download)$/.test(low)) return locale === "zh" ? "下载目录" : "Downloads";
  if (/^(documents|desktop|pictures|videos|music)$/.test(low)) {
    return locale === "zh" ? "用户资料目录" : "User library";
  }
  if (/^(wsl|docker|android|avd|sdk|ollama|huggingface|models)$/.test(low)) {
    return locale === "zh" ? "容器/镜像/模型目录" : "VM/SDK/Models";
  }
  if (/^(wechat|xwechat|wxwork|tencent|dingtalk|feishu|lark)/.test(low)) {
    return locale === "zh" ? "即时通讯数据目录" : "IM data folder";
  }
  if (/^(steam|games|epic|riot|xboxgames)/.test(low)) {
    return locale === "zh" ? "游戏数据目录" : "Game data";
  }
  if (/^(appdata|programdata|program files|program files \(x86\)|windows)$/.test(low)) {
    return locale === "zh" ? "系统/应用数据目录" : "System/App root";
  }
  return locale === "zh" ? "通用数据目录" : "General folder";
}
