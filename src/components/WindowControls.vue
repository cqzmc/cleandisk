<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

const props = withDefaults(
  defineProps<{ locale: "zh" | "en"; minimizeToTray?: boolean }>(),
  { minimizeToTray: true }
);
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const isMaximized = ref(false);
let unlistenResize: UnlistenFn | null = null;

function windowLabel(): string | null {
  return (
    (window as { __TAURI_INTERNALS__?: { metadata?: { currentWindow?: { label?: string } } } })
      .__TAURI_INTERNALS__?.metadata?.currentWindow?.label ?? null
  );
}

async function syncMaximized() {
  const label = windowLabel();
  if (!label) return;
  try {
    isMaximized.value = await invoke<boolean>("plugin:window|is_maximized", { label });
  } catch {}
}

async function minimize() {
  try {
    await invoke<boolean>("minimize_window");
  } catch {
    const label = windowLabel();
    if (!label) return;
    try {
      await invoke("plugin:window|minimize", { label });
    } catch {}
  }
}

async function toggleMaximize() {
  const label = windowLabel();
  if (!label) return;
  try {
    await invoke("plugin:window|toggle_maximize", { label });
    await syncMaximized();
  } catch {}
}

async function closeWindow() {
  const label = windowLabel();
  if (!label) return;
  try {
    await invoke("plugin:window|close", { label });
  } catch {}
}

onMounted(async () => {
  await syncMaximized();
  const label = windowLabel();
  if (!label) return;
  try {
    unlistenResize = await listen(
      "tauri://resize",
      () => {
        void syncMaximized();
      },
      { target: { kind: "Window", label } }
    );
  } catch {}
});

onUnmounted(() => {
  unlistenResize?.();
});
</script>

<template>
  <div class="cd-win-controls" role="group" :aria-label="t('窗口控制', 'Window controls')">
    <button
      type="button"
      class="cd-win-btn"
      :title="minimizeToTray ? t('后台运行', 'Run in background') : t('最小化', 'Minimize')"
      :aria-label="minimizeToTray ? t('后台运行', 'Run in background') : t('最小化', 'Minimize')"
      @click="minimize"
    >
      <svg width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.2" aria-hidden="true">
        <path d="M2 6h8" />
      </svg>
    </button>
    <button
      type="button"
      class="cd-win-btn"
      :title="isMaximized ? t('还原', 'Restore') : t('最大化', 'Maximize')"
      :aria-label="isMaximized ? t('还原', 'Restore') : t('最大化', 'Maximize')"
      @click="toggleMaximize"
    >
      <svg v-if="isMaximized" width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.15" aria-hidden="true">
        <rect x="2" y="4" width="6" height="6" rx="0.6" />
        <path d="M4 4V2.6c0-.33.27-.6.6-.6H9.4c.33 0 .6.27.6.6v4.8c0 .33-.27.6-.6.6H8" />
      </svg>
      <svg v-else width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.15" aria-hidden="true">
        <rect x="2.2" y="2.2" width="7.6" height="7.6" rx="0.8" />
      </svg>
    </button>
    <button
      type="button"
      class="cd-win-btn cd-win-btn-close"
      :title="t('关闭', 'Close')"
      :aria-label="t('关闭', 'Close')"
      @click="closeWindow"
    >
      <svg width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" aria-hidden="true">
        <path d="M2.5 2.5l7 7M9.5 2.5l-7 7" />
      </svg>
    </button>
  </div>
</template>
