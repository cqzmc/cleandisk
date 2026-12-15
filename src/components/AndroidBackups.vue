<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import Icon from "./Icon.vue";

interface Backup { id: string; device: string; original: string; bytes: number; created: string; removed: boolean }
const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
const backups = ref<Backup[]>([]);
const busy = ref(false);
const error = ref("");

async function refresh() {
  busy.value = true;
  error.value = "";
  try { backups.value = await invoke<Backup[]>("android_list_backups"); }
  catch (cause) { error.value = String(cause); }
  finally { busy.value = false; }
}

async function show(backup: Backup) {
  busy.value = true;
  error.value = "";
  try { await invoke("android_show_backup", { id: backup.id }); }
  catch (cause) { error.value = String(cause); }
  finally { busy.value = false; }
}

function onWindowFocus() {
  if (!busy.value) void refresh();
}

onMounted(() => {
  void refresh();
  window.addEventListener("focus", onWindowFocus);
});
onUnmounted(() => window.removeEventListener("focus", onWindowFocus));
</script>

<template>
  <section class="android-backups" :aria-busy="busy">
    <div class="backup-row">
      <p>{{ t("定位本地备份后，可直接复制回原设备路径。", "Reveal a backup in Explorer to copy it back to your device.") }}</p>
    </div>
    <p v-if="error" role="alert">{{ error }}</p>
    <p v-if="!busy && !backups.length">{{ t("暂无手机备份记录。", "No phone backups.") }}</p>
    <ul v-else>
      <li v-for="backup in backups" :key="backup.id" class="backup-row">
        <div>
          <strong>{{ backup.original }}</strong>
          <small>{{ backup.device }} · {{ formatBytes(backup.bytes) }} · {{ new Date(backup.created).toLocaleString() }} · {{ backup.removed ? t("已移除原件", "Original removed") : t("原件状态未知", "Status unknown") }}</small>
        </div>
        <button type="button" class="cd-button cd-button-outline" :disabled="busy" @click="show(backup)"><Icon name="folder" />{{ t("定位备份", "Reveal") }}</button>
      </li>
    </ul>
  </section>
</template>

<style scoped>
.android-backups { display: grid; gap: 10px; }
.android-backups ul { margin: 0; padding: 0; list-style: none; }
.backup-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 8px 0; border-bottom: 1px solid var(--cd-border); }
.backup-row strong { overflow-wrap: anywhere; }
.backup-row small { display: block; margin-top: 4px; }
.backup-row button { flex: none; }
</style>
