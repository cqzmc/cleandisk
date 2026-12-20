<script setup lang="ts">
import { computed, ref, watch, onMounted, onUnmounted } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { previewState, type PreviewFile } from "../localPreview";

const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
const dialog = ref<HTMLDialogElement>();
onMounted(() => dialog.value?.showModal());
const pin = ref<PreviewFile | null>(null);
const picking = ref(false);
const pickerError = ref(false);
const current = computed(() => previewState.value?.files[previewState.value.index]);
const files = computed(() => [pin.value, current.value].filter((f): f is PreviewFile => !!f));
type Content = { image?: string; cells: string[]; truncated: boolean };
const content = ref<(Content | null | undefined)[]>([]);
let turn = 0;
function close() {
  previewState.value = null;
  pin.value = null;
  dialog.value?.close();
}
function step(delta: number) {
  const state = previewState.value;
  if (!state) return;
  const n = state.files.length;
  let index = (state.index + n + delta) % n;
  if (state.files[index].path === pin.value?.path) index = (index + n + delta) % n;
  previewState.value = { files: state.files, index };
}
async function chooseComparison() {
  const state = previewState.value;
  const left = pin.value ?? current.value;
  if (picking.value || !state || !left) return;
  picking.value = true;
  pickerError.value = false;
  try {
    const path = await invoke<string | null>("choose_comparison_file");
    if (!path || state !== previewState.value || path === left.path) return;
    const files = [...state.files];
    let index = files.findIndex(f => f.path === path && !f.session_id);
    if (index < 0) index = files.push({ path, source: t("手动选择", "Selected file") }) - 1;
    pin.value = left;
    previewState.value = { files, index };
  } catch {
    pickerError.value = true;
  } finally {
    picking.value = false;
  }
}
function compare() {
  if (pin.value) pin.value = null;
  else { pin.value = current.value ?? null; step(1); }
}
watch(files, (items, previous, cleanup) => {
  const id = ++turn;
  if (!items.length) { content.value = []; return; }
  if (!dialog.value?.open) dialog.value?.showModal();
  const old = content.value;
  content.value = items.map(f => old[previous?.indexOf(f) ?? -1]);
  const timer = window.setTimeout(() => items.forEach(async (f, i) => {
    if (content.value[i] !== undefined) return;
    const timeout = window.setTimeout(() => {
      if (id === turn) content.value[i] = null;
    }, 5000);
    cleanup(() => clearTimeout(timeout));
    try {
      const data = await invoke<Content>("preview_office_file", {
        path: f.path, sessionId: f.session_id ?? null, itemId: f.id ?? null,
      });
      if (id === turn && content.value[i] === undefined) content.value[i] = data;
    } catch {
      if (id === turn) content.value[i] = null;
    } finally { clearTimeout(timeout); }
  }), 130);
  cleanup(() => clearTimeout(timer));
}, { immediate: true, flush: "post" });
onUnmounted(() => { turn++; });
</script>

<template>
  <dialog ref="dialog" class="local-preview" :aria-label="t('文件预览', 'File preview')"
    @cancel="$event.preventDefault(); close()" @keydown="$event.key === 'ArrowLeft' ? ($event.preventDefault(), step(-1)) : $event.key === 'ArrowRight' && ($event.preventDefault(), step(1))">
    <template v-if="previewState">
      <header class="cd-control-row">
        <strong>{{ t("只读预览", "Read-only preview") }}</strong>
        <template v-if="previewState.files.length > 1">
          <button class="cd-button cd-button-quiet" @click="step(-1)">← {{ t("上一份", "Previous") }}</button>
          <button class="cd-button cd-button-quiet" @click="step(1)">{{ t("下一份", "Next") }} →</button>
          <button class="cd-button cd-button-outline" @click="compare">{{ pin ? t("结束对比", "End comparison") : t("并排对比", "Compare") }}</button>
        </template>
        <button class="cd-button cd-button-quiet" :disabled="picking" @click="chooseComparison">{{ t("选文件对比", "Compare with file") }}</button>
        <button class="cd-button cd-button-outline ml-auto" @click="close">{{ t("关闭", "Close") }}</button>
      </header>
      <p v-if="pickerError" role="alert">{{ t("无法选择文件，请重试。", "Could not select file. Try again.") }}</p>
      <div class="columns">
        <section v-for="(file, i) in files" :key="file.path">
          <strong>{{ file.source }} {{ file.path.split(/[\\/]/).pop() }}</strong>
          <small class="cd-muted block">{{ file.path }}</small>
          <small v-if="file.modified_at">{{ new Date(file.modified_at).toLocaleString() }}</small>
          <p v-if="content[i] === undefined">{{ t("正在读取…", "Loading…") }}</p>
          <p v-else-if="!content[i]">{{ t("无法预览。仅支持 16 MB 内的本地图片、PDF 和 XLSX。", "Unavailable. Local images, PDFs and XLSX up to 16 MB only.") }}</p>
          <template v-else>
            <p v-if="content[i]?.truncated" class="cd-muted">{{ content[i]?.image ? t("仅显示首页", "First page only") : t("仅显示首表前 32 个非空单元格", "First 32 populated cells of sheet 1") }}</p>
            <img v-if="content[i]?.image" :src="content[i]?.image" alt="" @error="content[i] = null" />
            <template v-else>
              <small>{{ t("工作表摘要 · 原始值，公式未重算", "Worksheet summary · raw values, formulas not evaluated") }}</small>
              <div v-for="(cell, n) in content[i]?.cells" :key="n" class="cell">{{ cell }}</div>
            </template>
          </template>
        </section>
      </div>
    </template>
  </dialog>
</template>
