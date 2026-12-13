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
  <Teleport to="body">
    <div v-if="open" class="cmp-backdrop" role="presentation" @click.self="emit('close')">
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
                @click.stop="emit('toggle', file)"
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
              <button type="button" class="cd-button cd-button-quiet cd-button-icon-sm" :title="t('定位目录', 'Reveal folder')" @click.stop="emit('openLocation', file)">
                <Icon name="folder" :size="14" />
              </button>
              <button type="button" class="cd-button cd-button-quiet cd-button-icon-sm" :title="t('系统打开', 'Open externally')" @click.stop="emit('openMedia', file)">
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
  </Teleport>
</template>

<style scoped>
.cmp-backdrop {
  position: fixed;
  inset: 0;
  z-index: 90;
  display: grid;
  place-items: center;
  padding: 20px;
  background: rgba(15, 23, 20, 0.56);
  backdrop-filter: blur(4px);
}
.cmp-dialog {
  width: min(1240px, 96vw);
  max-height: 90vh;
  display: flex;
  flex-direction: column;
  background: var(--cd-surface);
  border: 1px solid var(--cd-border);
  border-radius: 14px;
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.28);
  overflow: hidden;
}
.cmp-head, .cmp-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 16px;
  border-bottom: 1px solid var(--cd-border);
}
.cmp-foot {
  border-bottom: 0;
  border-top: 1px solid var(--cd-border);
  font-size: 0.85rem;
  color: var(--cd-ink-2);
}
.cmp-head h3 { margin: 0; font-size: 1rem; font-weight: 650; }
.cmp-head small { color: var(--cd-ink-3); font-size: 0.78rem; }
.cmp-head-actions { display: flex; align-items: center; gap: 6px; flex: none; }
.cmp-page-ind { font-size: 0.8rem; color: var(--cd-ink-3); padding-inline: 4px; }
.cmp-grid {
  display: grid;
  grid-template-columns: repeat(var(--cmp-cols, 2), minmax(0, 1fr));
  gap: 12px;
  padding: 14px 16px;
  overflow-y: auto;
  flex: 1;
}
.cmp-card {
  display: flex;
  flex-direction: column;
  border: 1.5px solid var(--cd-border);
  border-radius: 10px;
  background: var(--cd-surface-subtle);
  overflow: hidden;
  transition: border-color 140ms ease, box-shadow 140ms ease;
}
.cmp-card.is-focused { border-color: var(--cd-accent); box-shadow: 0 0 0 2px var(--cd-accent-soft); }
.cmp-card.is-selected { border-color: var(--cd-danger-ink); }
.cmp-media {
  position: relative;
  height: min(44vh, 380px);
  background: #0f1412;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
}
.cmp-media img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
}
.cmp-placeholder { color: rgba(255, 255, 255, 0.45); }
.cmp-badges {
  position: absolute;
  top: 8px;
  left: 8px;
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.cmp-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 0.72rem;
  font-weight: 600;
}
.cmp-badge-best { background: var(--cd-accent); color: #fff; }
.cmp-badge-neutral { background: rgba(15, 20, 18, 0.72); color: #f3f7f5; }
.cmp-info { padding: 10px 12px 6px; display: grid; gap: 3px; min-width: 0; }
.cmp-info strong, .cmp-info small { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.cmp-info strong { font-size: 0.86rem; }
.cmp-info small { color: var(--cd-ink-3); font-size: 0.76rem; }
.cmp-metrics { display: flex; justify-content: space-between; gap: 8px; font-size: 0.78rem; color: var(--cd-ink-2); font-variant-numeric: tabular-nums; margin-top: 2px; }
.cmp-actions { display: flex; align-items: center; gap: 6px; padding: 8px 12px 10px; }
.cmp-toggle-btn { flex: 1; justify-content: center; }
@media (max-width: 820px) {
  .cmp-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (max-width: 540px) {
  .cmp-grid { grid-template-columns: 1fr; }
}
</style>
