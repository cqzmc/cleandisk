<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import Icon from "./Icon.vue";

export interface CompareFile {
  key: string;
  path: string;
  bytes: number;
  kind: string;
  deletable: boolean;
  time: string | null;
}

const props = defineProps<{
  open: boolean;
  locale: "zh" | "en";
  scanId: string;
  title: string;
  files: CompareFile[];
  recommendedKey?: string;
  sharpness?: Record<string, number>;
  selectedKeys: Set<string>;
  canSelect: (file: CompareFile) => boolean;
  thumbnails: Map<string, string | null>;
}>();

const emit = defineEmits<{
  close: [];
  toggle: [file: CompareFile];
  openLocation: [file: CompareFile];
  openMedia: [file: CompareFile];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const pageStart = ref(0);
const pageSize = 4;
const activeIndex = ref(0);
const hiResMap = ref(new Map<string, string>());
const loadingKeys = ref(new Set<string>());
let loadToken = 0;

const visibleFiles = computed(() => props.files.slice(pageStart.value, pageStart.value + pageSize));
const selectedCount = computed(() => props.files.filter((f) => props.selectedKeys.has(f.key)).length);

function detectMime(bytes: ArrayBuffer, path: string): string {
  const view = new Uint8Array(bytes, 0, Math.min(12, bytes.byteLength));
  if (view.length >= 4 && view[0] === 0x89 && view[1] === 0x50 && view[2] === 0x4e && view[3] === 0x47) return "image/png";
  if (view.length >= 2 && view[0] === 0xff && view[1] === 0xd8) return "image/jpeg";
  if (view.length >= 12 && view[0] === 0x52 && view[1] === 0x49 && view[2] === 0x46 && view[3] === 0x46 && view[8] === 0x57 && view[9] === 0x45 && view[10] === 0x42 && view[11] === 0x50) return "image/webp";
  if (view.length >= 4 && view[0] === 0x47 && view[1] === 0x49 && view[2] === 0x46 && view[3] === 0x38) return "image/gif";
  const ext = path.split(".").at(-1)?.toLowerCase() ?? "";
  if (ext === "jpg" || ext === "jpeg") return "image/jpeg";
  if (ext === "webp") return "image/webp";
  return "image/png";
}

function clearHiRes() {
  ++loadToken;
  for (const url of hiResMap.value.values()) {
    URL.revokeObjectURL(url);
  }
  hiResMap.value = new Map();
  loadingKeys.value = new Set();
}

async function loadVisibleHiRes() {
  if (!props.open || !props.scanId) return;
  const token = ++loadToken;
  const queue = visibleFiles.value.filter((f) => f.kind === "image" && !hiResMap.value.has(f.key));
  for (const file of queue) {
    if (token !== loadToken || !props.open) return;
    loadingKeys.value = new Set([...loadingKeys.value, file.key]);
    try {
      const bytes = await invoke<ArrayBuffer>("android_preview_image", { scanId: props.scanId, key: file.key });
      if (token !== loadToken || !props.open) return;
      if (bytes.byteLength) {
        const url = URL.createObjectURL(new Blob([bytes], { type: detectMime(bytes, file.path) }));
        const next = new Map(hiResMap.value);
        next.set(file.key, url);
        hiResMap.value = next;
      }
    } catch {
      // Keep list thumbnail fallback if high-res read fails.
    } finally {
      const nextLoading = new Set(loadingKeys.value);
      nextLoading.delete(file.key);
      loadingKeys.value = nextLoading;
    }
  }
}

watch(() => props.open, (isOpen) => {
  if (isOpen) {
    pageStart.value = 0;
    activeIndex.value = 0;
    void loadVisibleHiRes();
  } else {
    clearHiRes();
  }
});

watch([() => props.files, pageStart], () => {
  activeIndex.value = 0;
  if (props.open) void loadVisibleHiRes();
});

function imageSrc(file: CompareFile): string {
  return hiResMap.value.get(file.key) ?? props.thumbnails.get(file.key) ?? "";
}

const fileName = (file: CompareFile) => file.path.split("/").at(-1) ?? file.path;
const parentPath = (file: CompareFile) => {
  const slash = file.path.lastIndexOf("/");
  return slash < 0 ? t("存储根目录", "Storage root") : file.path.slice(0, slash);
};
const showTime = (file: CompareFile) => file.time?.replace("T", " ").slice(0, 16) || t("未知", "Unknown");

function onKeydown(e: KeyboardEvent) {
  if (!props.open) return;
  if (e.key === "Escape") {
    e.stopPropagation();
    emit("close");
    return;
  }
  const len = visibleFiles.value.length;
  if (!len) return;
  if (e.key === "ArrowRight") {
    e.preventDefault();
    activeIndex.value = (activeIndex.value + 1) % len;
  } else if (e.key === "ArrowLeft") {
    e.preventDefault();
    activeIndex.value = (activeIndex.value - 1 + len) % len;
  } else if (e.key === " ") {
    e.preventDefault();
    const target = visibleFiles.value[activeIndex.value];
    if (target && (props.selectedKeys.has(target.key) || props.canSelect(target))) {
      emit("toggle", target);
    }
  }
}

onMounted(() => window.addEventListener("keydown", onKeydown));
onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown);
  clearHiRes();
});
</script>

<template>
  <div v-if="open" class="cmp-backdrop" role="presentation" @click="$event.target === $event.currentTarget && emit('close')">
      <section class="cmp-dialog" role="dialog" aria-modal="true" :aria-label="title">
        <header class="cmp-head">
          <div class="min-w-0">
            <h3>{{ title }}</h3>
            <small>{{ t("← / → 切换 · Space 勾选 · Esc 关闭", "← / → Navigate · Space Select · Esc Close") }}</small>
          </div>
          <div class="cmp-head-actions">
            <template v-if="files.length > pageSize">
              <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="pageStart === 0" @click="pageStart = Math.max(0, pageStart - pageSize)">
                {{ t("上一组", "Prev") }}
              </button>
              <span class="cd-code cmp-page-ind">{{ Math.floor(pageStart / pageSize) + 1 }} / {{ Math.ceil(files.length / pageSize) }}</span>
              <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="pageStart + pageSize >= files.length" @click="pageStart += pageSize">
                {{ t("下一组", "Next") }}
              </button>
            </template>
            <button type="button" class="cd-button cd-button-quiet cd-button-icon-sm" :aria-label="t('关闭', 'Close')" @click="emit('close')">
              <Icon name="x" :size="16" />
            </button>
          </div>
        </header>

        <div class="cmp-grid" :style="{ '--cmp-cols': Math.min(visibleFiles.length, 4) }">
          <article
            v-for="(file, idx) in visibleFiles"
            :key="file.key"
            class="cmp-card"
            :class="{
              'is-focused': idx === activeIndex,
              'is-selected': selectedKeys.has(file.key),
              'is-recommended': recommendedKey === file.key,
            }"
            @click="activeIndex = idx"
          >
            <div class="cmp-media">
              <img v-if="imageSrc(file)" :src="imageSrc(file)" :alt="fileName(file)" />
              <div v-else class="cmp-placeholder">
                <Icon :name="file.kind === 'video' ? 'play' : 'image'" :size="28" />
              </div>
              <div class="cmp-badges">
                <span v-if="recommendedKey === file.key" class="cmp-badge cmp-badge-best" :title="t('按锐度与体积推荐', 'Best by sharpness & size')">
                  <Icon name="sparkles" :size="11" />{{ t("推荐", "Best") }}
                </span>
                <span v-if="sharpness && sharpness[file.key] != null" class="cmp-badge cmp-badge-neutral">
                  {{ t(`锐度 ${Math.round(sharpness[file.key])}`, `Sharp ${Math.round(sharpness[file.key])}`) }}
                </span>
                <span v-if="loadingKeys.has(file.key)" class="cmp-badge cmp-badge-neutral">{{ t("加载原图…", "Loading…") }}</span>
              </div>
            </div>

            <div class="cmp-info">
              <strong :title="file.path">{{ fileName(file) }}</strong>
              <small :title="parentPath(file)">{{ parentPath(file) }}</small>
              <div class="cmp-metrics">
                <span>{{ formatBytes(file.bytes) }}</span>
                <span>{{ showTime(file) }}</span>
              </div>
            </div>

            <div class="cmp-actions">
              <button
                type="button"
                class="cd-button cd-button-sm cmp-toggle-btn"
                :class="selectedKeys.has(file.key) ? 'cd-button-danger' : 'cd-button-outline'"
                :disabled="!selectedKeys.has(file.key) && !canSelect(file)"
                @click="$event.stopPropagation(); emit('toggle', file)"
              >
                <Icon :name="selectedKeys.has(file.key) ? 'trash' : 'check'" :size="13" />
                {{
                  selectedKeys.has(file.key)
                    ? t("已选", "Selected")
                    : !file.deletable
                      ? t("只读", "Read-only")
                      : canSelect(file)
                        ? t("选择", "Select")
                        : t("须保留", "Keep ≥1")
                }}
              </button>
              <button type="button" class="cd-button cd-button-quiet cd-button-icon-sm" :title="t('定位目录', 'Reveal folder')" @click="$event.stopPropagation(); emit('openLocation', file)">
                <Icon name="folder" :size="14" />
              </button>
              <button type="button" class="cd-button cd-button-quiet cd-button-icon-sm" :title="t('系统打开', 'Open externally')" @click="$event.stopPropagation(); emit('openMedia', file)">
                <Icon name="external-link" :size="14" />
              </button>
            </div>
          </article>
        </div>

        <footer class="cmp-foot">
          <span>
            {{ t(
              `共 ${files.length} 项 · 已选 ${selectedCount} 项 · 保留 ${files.length - selectedCount} 项`,
              `${files.length} items · ${selectedCount} selected · ${files.length - selectedCount} kept`
            ) }}
          </span>
          <button type="button" class="cd-button cd-button-primary cd-button-sm" @click="emit('close')">
            {{ t("完成", "Done") }}
          </button>
        </footer>
      </section>
    </div>
</template>
