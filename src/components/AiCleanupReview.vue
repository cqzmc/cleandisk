<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { normalizePath, type FolderSignal, type ObservedCleanupFolder } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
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
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const busy = ref(false);
const open = ref(false);
const error = ref("");
const advice = ref<Record<string, string>>({});
const selectedPaths = ref<Set<string>>(new Set());
const elapsedMs = ref(0);
let tickTimer: number | null = null;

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
  if (sec < 1.5) return t("整理目录元数据…", "Preparing metadata…");
  if (sec < 5) return t(`${props.model} 评估中…`, `Evaluating with ${props.model}…`);
  return t("生成核查建议…", "Generating advice…");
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
  const folders = props.folders;
  open.value = true;
  busy.value = true;
  error.value = "";
  advice.value = {};
  startClock();
  try {
    const result = await invoke<Array<{ id: number; advice: string }>>("review_cleanup_folders", {
      request: {
        endpoint: props.endpoint,
        model: props.model,
        api_key: props.apiKey,
        language: props.locale,
        items: folders.map(({ node, signal }, id) => ({
          id,
          signal,
          size_mib: Math.round(node.ondisk_bytes / 1048576),
          files: node.file_count,
          in_app_data: /\\appdata\\(?:local|roaming|locallow)\\/.test(normalizePath(node.path)),
        })),
      },
    });
    if (request === revision) {
      advice.value = Object.fromEntries(
        result.flatMap(({ id, advice }) => (folders[id] ? [[folders[id].node.path, advice]] : []))
      );
    }
  } catch (e) {
    if (request === revision) error.value = String(e);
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
        :disabled="busy"
        @click="review"
      >
        <Icon name="sparkles" :size="13" :class="{ 'cd-pulse-icon': busy }" />
        <span>{{ busy ? t("分析中…", "Reviewing…") : t("AI 评估", "AI review") }}</span>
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
            ? t("规则外疑似缓存/日志目录。核实后可勾选并经由安全隔离区或回收站清理；AI 仅接收类型、大小与文件数。", "Unruled cache/log clues. Verify before selecting to clean via safe vault/Recycle Bin; AI sees only type, size, and file count.")
            : t("扫描磁盘后显示规则外疑似缓存目录。", "Scan drive to surface extra cache clues.")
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
          <p v-else class="mt-1 pl-5" style="color: var(--cd-ink-2)">
            {{ advice[node.path] ?? t(...labels[signal]) }}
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
            {{ t("勾选复核确认的目录即可安全清理", "Select verified folders to clean safely") }}
          </template>
        </span>
        <div class="cd-control-row">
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
