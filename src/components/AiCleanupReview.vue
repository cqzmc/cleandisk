<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { normalizePath, type FolderSignal, type ObservedCleanupFolder } from "../scanInsights";
import { openPathMenu, pushToast } from "../uiFeedback";
import Icon from "./Icon.vue";
import type { DirNode } from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  folders: ObservedCleanupFolder[];
  endpoint: string;
  model: string;
  apiKey: string;
}>();
const emit = defineEmits<{
  configure: [];
  locate: [node: DirNode];
  "clean-folders": [nodes: DirNode[]];
}>();
type FolderVerdict = "clean" | "review" | "keep";

interface ObservedFolderAiMeta {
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

interface FolderAdviceEntry {
  verdict: FolderVerdict;
  advice: string;
}

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const busy = ref(false);
const open = ref(false);
const error = ref("");
const advice = ref<Record<string, FolderAdviceEntry>>({});
const metaByPath = ref<Record<string, ObservedFolderAiMeta>>({});
const selectedPaths = ref<Set<string>>(new Set());
const elapsedMs = ref(0);
let tickTimer: number | null = null;

const cleanRecommendedPaths = computed(() =>
  props.folders
    .map(({ node }) => node.path)
    .filter((p) => advice.value[p]?.verdict === "clean")
);

function selectCleanRecommended() {
  if (!cleanRecommendedPaths.value.length) return;
  const next = new Set(selectedPaths.value);
  for (const p of cleanRecommendedPaths.value) next.add(p);
  selectedPaths.value = next;
}

function verdictMeta(v: FolderVerdict): { zh: string; en: string; cls: string } {
  if (v === "clean") return { zh: "可清理", en: "Safe", cls: "hw-chip hw-chip-ok" };
  if (v === "keep") return { zh: "建议保留", en: "Keep", cls: "hw-chip hw-chip-danger" };
  return { zh: "待复核", en: "Review", cls: "hw-chip hw-chip-warn" };
}

function formatMetaHint(meta?: ObservedFolderAiMeta): string {
  if (!meta) return "";
  const parts: string[] = [];
  if (meta.top_extensions.length) {
    parts.push(meta.top_extensions.slice(0, 2).join(" · "));
  }
  if (typeof meta.newest_age_days === "number") {
    parts.push(
      meta.newest_age_days === 0
        ? t("今日写入", "Modified today")
        : t(`最近 ${meta.newest_age_days} 天`, `Newest ${meta.newest_age_days}d ago`)
    );
  }
  if (meta.has_locked_sample) {
    parts.push(t("存在占用文件", "Locked file detected"));
  }
  return parts.join(" · ");
}

const selectedNodes = computed(() =>
  props.folders.filter(({ node }) => selectedPaths.value.has(node.path)).map(({ node }) => node)
);
const selectedBytes = computed(() =>
  selectedNodes.value.reduce((sum, node) => sum + node.ondisk_bytes, 0)
);

function toggleFolder(path: string) {
  const next = new Set(selectedPaths.value);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  selectedPaths.value = next;
}

const labels: Record<FolderSignal, [string, string]> = {
  cache: ["疑似缓存", "Possible cache"],
  logs: ["疑似日志", "Possible logs"],
  crash_reports: ["疑似崩溃报告", "Possible crash reports"],
};
const phaseText = computed(() => {
  const sec = elapsedMs.value / 1000;
  if (sec < 1.2) return t("采集目录特征…", "Sampling metadata…");
  return t(`风险评估中 (${props.model})`, `Assessing (${props.model})`);
});

function startClock() {
  stopClock();
  const started = performance.now();
  elapsedMs.value = 0;
  tickTimer = window.setInterval(() => {
    elapsedMs.value = performance.now() - started;
  }, 100);
}
function stopClock() {
  if (tickTimer !== null) {
    window.clearInterval(tickTimer);
    tickTimer = null;
  }
}

let revision = 0;
watch(
  () => [props.folders, props.endpoint, props.model, props.apiKey, props.locale],
  () => {
    ++revision;
    busy.value = false;
    stopClock();
    advice.value = {};
    metaByPath.value = {};
    error.value = "";
    selectedPaths.value = new Set();
  }
);
onUnmounted(stopClock);

async function review() {
  if (!props.apiKey || !props.endpoint || !props.model) {
    emit("configure");
    return;
  }
  const request = ++revision;
  const folders = [...props.folders].sort((a, b) => b.node.ondisk_bytes - a.node.ondisk_bytes);
  open.value = true;
  busy.value = true;
  error.value = "";
  advice.value = {};
  startClock();
  try {
    const CHUNK_SIZE = 4;
    const accumulated: Record<string, { verdict: FolderVerdict; advice: string }> = {};
    const accumulatedMeta: Record<string, ObservedFolderAiMeta> = {};

    for (let offset = 0; offset < folders.length; offset += CHUNK_SIZE) {
      const batch = folders.slice(offset, offset + CHUNK_SIZE);
      let metas: ObservedFolderAiMeta[] = [];
      try {
        metas = await invoke<ObservedFolderAiMeta[]>("inspect_observed_folders_metadata", {
          paths: batch.map(({ node }) => node.path),
        });
      } catch {
        metas = [];
      }
      if (request !== revision) return;
      if (metas.length === batch.length) {
        batch.forEach(({ node }, idx) => {
          accumulatedMeta[node.path] = metas[idx];
        });
        metaByPath.value = { ...accumulatedMeta };
      }

      const result = await invoke<Array<{ id: number; verdict?: string; advice: string }>>("review_cleanup_folders", {
        request: {
          endpoint: props.endpoint,
          model: props.model,
          api_key: props.apiKey,
          language: props.locale,
          items: batch.map(({ node, signal }, id) => {
            const meta = metas[id];
            return {
              id,
              signal,
              size_mib: Math.round(node.ondisk_bytes / 1048576),
              files: node.file_count,
              in_app_data: /\\appdata\\(?:local|roaming|locallow)\\/.test(normalizePath(node.path)),
              sanitized_path: meta?.sanitized_path,
              location_kind: meta?.location_kind,
              top_extensions: meta?.top_extensions ?? [],
              newest_age_days: meta?.newest_age_days,
              oldest_age_days: meta?.oldest_age_days,
              largest_file_mib: meta?.largest_file_mib,
              nested_dir_count: meta?.nested_dir_count ?? 0,
              has_db_files: meta?.has_db_files ?? false,
              has_config_or_cred: meta?.has_config_or_cred ?? false,
              has_executables: meta?.has_executables ?? false,
              has_user_docs: meta?.has_user_docs ?? false,
              has_locked_sample: meta?.has_locked_sample ?? false,
              truncated: meta?.truncated ?? false,
            };
          }),
        },
      });
      if (request !== revision) return;
      for (const { id, verdict, advice: text } of result) {
        if (!batch[id]) continue;
        const normalizedVerdict: FolderVerdict =
          verdict === "clean" || verdict === "keep" ? verdict : "review";
        accumulated[batch[id].node.path] = { verdict: normalizedVerdict, advice: text };
      }
      advice.value = { ...accumulated };
    }

    if (request === revision) {
      const entries = Object.values(accumulated);
      const cleanCnt = entries.filter((x) => x.verdict === "clean").length;
      const reviewCnt = entries.filter((x) => x.verdict === "review").length;
      const keepCnt = entries.filter((x) => x.verdict === "keep").length;
      const parts: string[] = [];
      if (cleanCnt) parts.push(props.locale === "zh" ? `可清理 ${cleanCnt}` : `${cleanCnt} safe`);
      if (reviewCnt) parts.push(props.locale === "zh" ? `待复核 ${reviewCnt}` : `${reviewCnt} review`);
      if (keepCnt) parts.push(props.locale === "zh" ? `建议保留 ${keepCnt}` : `${keepCnt} keep`);
      pushToast(
        entries.length
          ? t(
              `核查评估完成（${entries.length} 项）：${parts.join("，")}`,
              `Folder check done (${entries.length}): ${parts.join(", ")}`
            )
          : t("未返回评估结果，请重试", "No assessment returned; retry"),
        entries.length ? "ok" : "info",
        4000
      );
    }
  } catch (e) {
    if (request === revision) {
      const msg = String(e);
      error.value = msg;
      pushToast(msg, "error", 5000);
    }
  } finally {
    if (request === revision) {
      busy.value = false;
      stopClock();
    }
  }
}
</script>

<template>
  <section class="ai-findings-box">
    <div class="flex flex-wrap items-center gap-2">
      <button
        class="flex items-center gap-2 font-semibold text-xs"
        :aria-expanded="open"
        @click="open = !open"
      >
        <Icon :name="open ? 'chevron-down' : 'chevron-right'" :size="13" />
        <span>{{ t("待核查目录", "Folders for review") }}</span>
        <span class="hw-chip hw-chip-neutral cd-code">{{ folders.length }}</span>
      </button>
      <button
        v-if="folders.length"
        class="cd-button cd-button-outline cd-button-sm ml-auto"
        :class="{ 'cd-ai-busy-btn': busy }"
        :disabled="busy"
        @click="review"
      >
        <span v-if="busy" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
        <Icon v-else name="sparkles" :size="13" />
        <span>{{ busy ? t("评估中…", "Assessing…") : t("风险评估", "Risk check") }}</span>
      </button>
    </div>

    <template v-if="open">
      <div v-if="busy" class="cd-work-strip" role="status">
        <div class="flex items-center gap-2 text-xs">
          <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
          <span class="font-medium" style="color: var(--cd-ink)">{{ phaseText }}</span>
          <span class="cd-code cd-muted ml-auto">{{ (elapsedMs / 1000).toFixed(1) }}s</span>
        </div>
        <div class="cd-progress-track cd-progress-track-thin">
          <div class="cd-progress-fill cd-progress-indeterminate" />
        </div>
      </div>

      <p v-else class="text-xs" style="color: var(--cd-ink-2)">
        {{
          folders.length
            ? t("规则外疑似缓存/日志（仅上传脱敏特征）", "Unruled cache/log clues (anonymized metadata only)")
            : t("扫描磁盘后显示规则外目录线索", "Scan drive to surface extra cache clues")
        }}
      </p>

      <p v-if="error" class="text-xs" role="alert" style="color: var(--cd-danger-ink)">
        {{ error }}
      </p>

      <ul v-if="folders.length" class="divide-y text-xs">
        <li
          v-for="({ node, signal }, idx) in folders"
          :key="node.path"
          class="py-2"
          @contextmenu="openPathMenu($event, node.path)"
        >
          <div class="flex items-center justify-between gap-2.5">
            <input
              type="checkbox"
              class="shrink-0"
              :checked="selectedPaths.has(node.path)"
              :aria-label="t(`选择 ${node.path}`, `Select ${node.path}`)"
              @change="toggleFolder(node.path)"
            />
            <button
              class="truncate text-left font-mono hover:underline flex-1 min-w-0"
              :title="node.path"
              @click="emit('locate', node)"
            >
              {{ node.path }}
            </button>
            <span class="tabular-nums shrink-0 cd-code">{{ formatBytes(node.ondisk_bytes) }}</span>
          </div>
          <div
            v-if="busy && !advice[node.path]"
            class="cd-skeleton-wave mt-1.5 h-3"
            :style="{ width: `${62 + ((idx * 13) % 28)}%`, animationDelay: `${idx * 90}ms` }"
          />
          <div v-else-if="advice[node.path]" class="mt-1 pl-5 space-y-1">
            <div class="flex flex-wrap items-center gap-1.5">
              <span :class="verdictMeta(advice[node.path].verdict).cls">
                {{ t(verdictMeta(advice[node.path].verdict).zh, verdictMeta(advice[node.path].verdict).en) }}
              </span>
              <span v-if="formatMetaHint(metaByPath[node.path])" class="text-[11px] cd-muted cd-code">
                {{ formatMetaHint(metaByPath[node.path]) }}
              </span>
            </div>
            <p class="leading-relaxed" style="color: var(--cd-ink-2)">
              {{ advice[node.path].advice }}
            </p>
          </div>
          <p v-else class="mt-1 pl-5" style="color: var(--cd-ink-2)">
            {{ t(...labels[signal]) }}
          </p>
        </li>
      </ul>

      <div v-if="folders.length" class="cd-control-row justify-between flex-wrap gap-2 pt-1">
        <span class="text-xs cd-muted">
          <template v-if="selectedNodes.length">
            {{ t("已选", "Selected") }} {{ selectedNodes.length }} {{ t("个目录", "folders") }} ·
            <strong class="cd-number">{{ formatBytes(selectedBytes) }}</strong>
          </template>
          <template v-else>
            {{ t("勾选已复核目录即可清理", "Select verified folders to clean") }}
          </template>
        </span>
        <div class="cd-control-row">
          <button
            v-if="cleanRecommendedPaths.length"
            type="button"
            class="cd-button cd-button-outline cd-button-xs"
            @click="selectCleanRecommended"
          >
            {{ t(`勾选可清理 (${cleanRecommendedPaths.length})`, `Select safe (${cleanRecommendedPaths.length})`) }}
          </button>
          <button
            v-if="selectedNodes.length"
            type="button"
            class="cd-button cd-button-quiet cd-button-xs"
            @click="selectedPaths = new Set()"
          >
            {{ t("清空", "Clear") }}
          </button>
          <button
            type="button"
            class="cd-button cd-button-primary cd-button-xs"
            :disabled="!selectedNodes.length"
            @click="emit('clean-folders', selectedNodes)"
          >
            {{ t("清理所选", "Clean selected") }}
          </button>
        </div>
      </div>
    </template>
  </section>
</template>
