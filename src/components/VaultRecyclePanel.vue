<script setup lang="ts">
import { showPreview } from "../localPreview";
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes, formatSignedBytes } from "../format";
import { openPathMenu } from "../uiFeedback";
import AppSelect from "./AppSelect.vue";
import DatePicker from "./DatePicker.vue";
import Icon from "./Icon.vue";
import type { RecycleBinEntry, RecycleBinQuotaInfo, VaultItem, VaultSession, VolumeInfo } from "../types";

const props = defineProps<{
  section: "vault" | "recycle";
  locale: "zh" | "en";
  drive: string;
  volumes: VolumeInfo[];
  initialSessionId?: string;
}>();
const emit = defineEmits<{
  "refresh-overview": [];
}>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
const sessions = ref<VaultSession[]>([]);
const expandedSession = ref("");
const items = ref<VaultItem[]>([]);
const recycleDrive = ref(props.drive.slice(0, 2));
const recycleQuota = ref<RecycleBinQuotaInfo | null>(null);
const entries = ref<RecycleBinEntry[]>([]);
const selection = ref<Set<string>>(new Set());
const query = ref("");
const dateFilter = ref("");
const showHistory = ref(false);
const loading = ref(false);
const busy = ref(false);
const message = ref("");
const error = ref("");
const restoreFailures = ref<string[]>([]);
const detailLoading = ref(false);
const dialog = ref<HTMLDialogElement | null>(null);
const confirmation = ref<{ kind: "vault"; session: VaultSession } | { kind: "recycle"; paths: string[] } | null>(null);
let request = 0;
let detailRequest = 0;

const recycleDriveOptions = computed(() =>
  props.volumes.length
    ? props.volumes.map((v) => ({
        value: v.root.slice(0, 2),
        label: [v.root.slice(0, 2), v.label].filter(Boolean).join(" "),
      }))
    : [{ value: props.drive.slice(0, 2), label: props.drive.slice(0, 2) }]
);

const activeSessions = computed(() => sessions.value.filter((session) => session.status === "active"));
const vaultBytes = computed(() => activeSessions.value.reduce((bytes, session) => bytes + session.total_bytes, 0));
const activeCount = computed(() => activeSessions.value.reduce((count, session) => count + session.item_count, 0));
const sessionDateSet = computed(() => {
  const set = new Set<string>();
  for (const session of sessions.value) {
    const dt = new Date(session.created_at);
    if (!Number.isNaN(dt.getTime())) {
      const iso = `${dt.getFullYear()}-${String(dt.getMonth() + 1).padStart(2, "0")}-${String(dt.getDate()).padStart(2, "0")}`;
      set.add(iso);
    }
  }
  return set;
});
const displayedSessions = computed(() => {
  const start = dateFilter.value ? new Date(`${dateFilter.value}T00:00:00`) : null;
  const end = start ? new Date(start) : null;
  if (end) end.setDate(end.getDate() + 1);
  return sessions.value.filter((session) => {
    if (!showHistory.value && !["active", "purging"].includes(session.status) && session.session_id !== props.initialSessionId) return false;
    if (!start || !end) return true;
    const timestamp = Date.parse(session.created_at);
    return timestamp >= start.getTime() && timestamp < end.getTime();
  });
});
const displayedItems = computed(() => {
  const term = query.value.trim().replaceAll("/", "\\").toLowerCase();
  return items.value.filter((item) => !term || item.orig_path.toLowerCase().includes(term));
});
const filteredEntries = computed(() => {
  const term = query.value.trim().toLowerCase();
  return entries.value.filter((entry) => !term || entry.original_path.toLowerCase().includes(term));
});
const selectedEntries = computed(() => entries.value.filter((entry) => selection.value.has(entry.index_path)));
const allFilteredRecycleSelected = computed(
  () =>
    filteredEntries.value.length > 0 &&
    filteredEntries.value.every((entry) => selection.value.has(entry.index_path))
);

function toggleAllFilteredRecycle(checked: boolean) {
  const next = new Set(selection.value);
  for (const entry of filteredEntries.value) {
    if (checked) next.add(entry.index_path);
    else next.delete(entry.index_path);
  }
  selection.value = next;
}

function fileLabel(path: string) {
  return path.slice(Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/")) + 1) || path;
}
function parentFolder(path: string) {
  return path.slice(0, -fileLabel(path).length);
}
function formatTime(iso: string) {
  const time = new Date(iso);
  return Number.isNaN(time.getTime()) ? iso : time.toLocaleString(props.locale === "zh" ? "zh-CN" : "en",
    { dateStyle: "medium", timeStyle: "short" });
}
function inCooldown(session: VaultSession) {
  return Date.parse(session.cooling_until) > Date.now();
}
function sessionState(status: string) {
  if (status === "active") return t("隔离中", "In vault");
  if (status === "rolled_back") return t("已还原", "Restored");
  if (status === "purged") return t("已清空", "Purged");
  if (status === "purging") return t("清空未完成", "Purge incomplete");
  return status;
}
function toggleEntry(path: string) {
  const next = new Set(selection.value);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  selection.value = next;
}

async function reload() {
  const id = ++request;
  const section = props.section;
  loading.value = true;
  error.value = "";
  try {
    if (section === "vault") {
      const data = await invoke<VaultSession[]>("list_vault_sessions", { pathQuery: query.value.trim() || null });
      if (id === request) sessions.value = data;
    } else {
      const drive = recycleDrive.value;
      const [quota, listed] = await Promise.all([
        invoke<RecycleBinQuotaInfo>("get_recycle_bin_quota", { drive }),
        invoke<RecycleBinEntry[]>("list_recycle_bin", { drive }),
      ]);
      if (id === request) {
        recycleQuota.value = quota;
        entries.value = listed;
        selection.value = new Set();
      }
    }
  } catch (e) {
    if (id === request) error.value = String(e);
  } finally {
    if (id === request) loading.value = false;
  }
}

async function loadItems(sessionId: string) {
  const id = ++detailRequest;
  detailLoading.value = true;
  items.value = [];
  try {
    const data = await invoke<VaultItem[]>("get_vault_session_items", { sessionId });
    if (id === detailRequest && expandedSession.value === sessionId) items.value = data;
  } catch (e) {
    if (id === detailRequest) error.value = String(e);
  } finally {
    if (id === detailRequest) detailLoading.value = false;
  }
}

function toggleSession(sessionId: string) {
  if (expandedSession.value === sessionId) {
    expandedSession.value = "";
    ++detailRequest;
  } else {
    expandedSession.value = sessionId;
    void loadItems(sessionId);
  }
}

function previewVaultItem(session: VaultSession, item: VaultItem) {
  if (busy.value || session.status !== "active" || item.is_dir || item.item_status !== "quarantined") return;
  showPreview(displayedItems.value.filter(i => !i.is_dir && i.item_status === "quarantined")
    .map(i => ({ path: i.orig_path, session_id: session.session_id, id: i.id, modified_at: i.moved_at, source: t("隔离于", "Archived") })), item.orig_path);
}

async function restore(sessionId: string, itemIds?: number[], alternateItemId?: number) {
  if (busy.value) return;
  busy.value = true;
  message.value = "";
  error.value = "";
  restoreFailures.value = [];
  try {
    const report = await invoke<{ restored_items: number; failed_items: number; alternate_path?: string; errors?: string[] }>("rollback_vault_session",
      { sessionId, itemIds: itemIds ?? null, alternateItemId: alternateItemId ?? null });
    if (report.restored_items || !report.failed_items) {
      message.value = report.alternate_path
        ? t(`已另存到 ${report.alternate_path}`, `Restored to ${report.alternate_path}`)
        : t("已还原 " + report.restored_items + " 项", "Restored " + report.restored_items + " items");
    }
    await reload();
    emit("refresh-overview");
    if (expandedSession.value === sessionId) await loadItems(sessionId);
    if (report.failed_items) error.value = t("有 " + report.failed_items + " 项还原失败。", report.failed_items + " items could not be restored.");
    restoreFailures.value = report.errors ?? [];
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function openWindowsRecycleBin() {
  try {
    await invoke("open_windows_recycle_bin");
  } catch (err) {
    error.value = String(err);
  }
}

async function openConfirmation(action: NonNullable<typeof confirmation.value>) {
  confirmation.value = action;
  error.value = "";
  await nextTick();
  dialog.value?.showModal();
}

async function purge() {
  const action = confirmation.value;
  if (!action || busy.value) return;
  busy.value = true;
  message.value = "";
  error.value = "";
  try {
    if (action.kind === "vault") {
      const receipt = await invoke<{ purged_bytes: number; volume_space: { root: string; before: number | null; after: number | null }[] }>("purge_vault_session", {
        sessionId: action.session.session_id, forceOverrideCooling: inCooldown(action.session),
      });
      message.value = t("已清空 ", "Purged ") + formatBytes(receipt.purged_bytes)
        + receipt.volume_space.map(row => " · " + row.root + t(" 可用空间观测变化 ", " observed change ")
          + (row.before != null && row.after != null ? formatSignedBytes(row.after - row.before) : t("待核实", "Unknown"))).join("");
      if (expandedSession.value === action.session.session_id) expandedSession.value = "";
    } else {
      const report = await invoke<{ purged_count: number; failed_count: number; actual_freed_bytes?: number | null }>(
        "purge_recycle_bin", { indexPaths: action.paths });
      message.value = t("已删除 " + report.purged_count + " 项", "Deleted " + report.purged_count + " items")
        + (report.purged_count ? t(" · 可用空间变化 ", " · Free space change ")
          + (report.actual_freed_bytes != null ? formatSignedBytes(report.actual_freed_bytes) : t("未测得", "Unavailable")) : "");
      if (report.failed_count) message.value += t(" · 失败 " + report.failed_count + " 项", " · Failed " + report.failed_count);
    }
    dialog.value?.close();
    await reload();
    emit("refresh-overview");
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

watch([() => props.section, recycleDrive], () => {
  expandedSession.value = props.section === "vault" ? props.initialSessionId ?? "" : "";
  items.value = [];
  ++detailRequest;
  selection.value = new Set();
  query.value = "";
  dateFilter.value = "";
  message.value = "";
  restoreFailures.value = [];
  if (props.section === "recycle") {
    entries.value = [];
    recycleQuota.value = null;
  }
  void reload();
  if (expandedSession.value) void loadItems(expandedSession.value);
}, { immediate: true });

watch(query, (_, __, onCleanup) => {
  if (props.section !== "vault") return;
  ++request;
  const timer = window.setTimeout(() => void reload(), 220);
  onCleanup(() => window.clearTimeout(timer));
});

watch(() => props.initialSessionId, (id) => {
  if (!id || props.section !== "vault") return;
  expandedSession.value = id;
  void loadItems(id);
});
watch(() => props.drive, (drive) => {
  if (props.section === "recycle") recycleDrive.value = drive.slice(0, 2);
});

let lastFocusReload = 0;
function onWindowFocus() {
  const now = Date.now();
  if (loading.value || busy.value || now - lastFocusReload < 2000) return;
  lastFocusReload = now;
  void reload();
}
onMounted(() => window.addEventListener("focus", onWindowFocus));
onUnmounted(() => window.removeEventListener("focus", onWindowFocus));
</script>

<template>
  <section class="cd-content-stack">
    <div v-if="section === 'vault'" class="recovery-summary">
      <Icon name="archive-restore" :size="25" />
      <div>
        <strong>{{ t("已隔离", "In vault") }} {{ activeCount.toLocaleString() }} {{ t("项", "items") }} · {{ formatBytes(vaultBytes) }}</strong>
        <small>{{ t("可还原到原位置，保护期结束后不会自动删除。", "Restore to the original location. Files stay here after protection ends.") }}</small>
      </div>
    </div>
    <div v-else class="recovery-summary">
      <Icon name="trash" :size="24" />
      <div>
        <strong>{{ t("回收站占用", "Recycle Bin usage") }} {{ recycleQuota ? formatBytes(recycleQuota.current_used_bytes) : "—" }}</strong>
        <small>{{ t("在 Windows 回收站中选择文件并还原。", "Select files in the Windows Recycle Bin to restore them.") }}</small>
      </div>
      <button type="button" class="cd-button cd-button-outline cd-button-sm ml-auto" @click="openWindowsRecycleBin">
        {{ t("打开回收站", "Open Recycle Bin") }}
      </button>
    </div>
    <div class="cd-control-row recovery-toolbar" :class="{ 'vault-toolbar': section === 'vault' }">
      <template v-if="section === 'recycle'">
        <div class="cd-inline-field">
          <span id="recycle-drive-label">{{ t("磁盘", "Drive") }}</span>
          <AppSelect
            v-model="recycleDrive"
            :options="recycleDriveOptions"
            :disabled="busy"
            aria-labelledby="recycle-drive-label"
          />
        </div>
        <label class="cd-search"><Icon name="search" :size="15" />
          <input v-model="query" type="search" :aria-label="t('筛选回收站', 'Filter Recycle Bin')" :placeholder="t('筛选原始路径', 'Filter original path')" />
        </label>
      </template>
      <div v-if="section === 'vault'" class="cd-control-row vault-filters">
        <label class="cd-search cd-search-sm"><Icon name="search" :size="15" />
          <input v-model="query" type="search" :aria-label="t('查找隔离文件原路径', 'Search original vault file paths')"
            :placeholder="t('文件名或目录', 'Name or folder')" />
        </label>
        <DatePicker
          v-model="dateFilter"
          :locale="locale"
          :placeholder="t('按日期筛选', 'Filter by date')"
          :aria-label="t('隔离日期', 'Quarantine date')"
          :highlighted-dates="sessionDateSet"
        />
        <label class="cd-inline-field"><input :checked="showHistory" type="checkbox" @change="showHistory = ($event.target as HTMLInputElement).checked" />{{ t("含历史记录", "Include history") }}</label>
      </div>
    </div>
    <p v-if="message" role="status" class="cd-inline-note">{{ message }}</p>
    <p v-if="error && !confirmation" role="alert" class="cd-inline-note cd-error break-all">{{ error }}</p>
    <ul v-if="restoreFailures.length" class="cd-muted break-all">
      <li v-for="(failure, index) in restoreFailures" :key="index">{{ failure }}</li>
    </ul>

    <template v-if="section === 'vault'">
      <div v-if="!displayedSessions.length" class="cd-empty">
        <Icon name="archive" :size="23" />
        <span>{{ loading ? t("正在读取隔离记录…", "Loading vault records…")
          : query || dateFilter ? t("没有匹配的隔离记录", "No matching vault records") : t("暂无隔离记录", "No vault records") }}</span>
        <small v-if="!loading && !query && !dateFilter">{{ t("永久删除的文件无法还原。", "Permanently deleted files cannot be restored.") }}</small>
      </div>
      <div v-else class="recovery-list">
        <article v-for="session in displayedSessions" :key="session.session_id" class="recovery-record">
          <button type="button" class="recovery-record-top" :aria-expanded="expandedSession === session.session_id" @click="toggleSession(session.session_id)">
            <Icon :name="expandedSession === session.session_id ? 'chevron-down' : 'chevron-right'" :size="15" />
            <strong>{{ formatTime(session.created_at) }}</strong>
            <span class="recovery-record-meta">{{ session.mode === "cross_volume" ? t("跨盘隔离", "Cross-drive") : t("同盘隔离", "Same drive") }}</span>
            <span class="recovery-record-meta ml-auto">{{ session.item_count }} {{ t("项", "items") }} · {{ formatBytes(session.total_bytes) }}</span>
            <small>{{ sessionState(session.status) }}</small>
          </button>
          <div v-if="expandedSession === session.session_id" class="recovery-record-detail">
            <div v-if="session.status === 'active' || session.status === 'purging'" class="cd-control-row">
              <button v-if="session.status === 'active' && !query.trim()" class="cd-button cd-button-primary cd-button-sm" :disabled="busy" @click="restore(session.session_id)">{{ t("全部还原", "Restore all") }}</button>
              <small v-if="inCooldown(session)" class="cd-muted">{{ t("保护至", "Protected until") }} {{ formatTime(session.cooling_until) }}</small>
              <button
                v-if="!query.trim()"
                type="button"
                class="cd-button cd-button-quiet cd-button-sm cd-error ml-auto"
                :disabled="busy"
                @click="openConfirmation({kind: 'vault', session})"
              >
                <Icon name="trash" :size="13" />
                {{ session.status === 'purging' ? t("继续清空", "Resume purge") : inCooldown(session)
                  ? t("立即清空", "Purge early") : t("彻底删除", "Permanent delete") }}
              </button>
            </div>
            <p v-if="detailLoading" class="cd-muted">{{ t("正在读取文件…", "Loading files…") }}</p>
            <ul v-else class="recovery-files">
              <li
                v-for="item in displayedItems"
                :key="item.id"
                :tabindex="session.status === 'active' && !item.is_dir && item.item_status === 'quarantined' ? 0 : undefined"
                @keydown="$event.key === ' ' && $event.target === $event.currentTarget && ($event.preventDefault(), previewVaultItem(session, item))"
                @contextmenu="
                  openPathMenu(
                    $event,
                    ['quarantined', 'moving', 'verified'].includes(item.item_status) ? item.vault_path : item.orig_path,
                    ['quarantined', 'moving', 'verified'].includes(item.item_status)
                      ? {
                          secondaryPath: item.orig_path,
                          secondaryLabelZh: '原始目录',
                          secondaryLabelEn: 'Original folder',
                        }
                      : undefined
                  )
                "
              >
                <span class="recovery-file" :title="item.orig_path">
                  <strong class="truncate">{{ fileLabel(item.orig_path) }}</strong>
                  <small class="truncate">{{ parentFolder(item.orig_path) }}</small>
                </span>
                <span class="cd-number">{{ formatBytes(item.size_bytes) }}</span>
                <span v-if="item.item_status === 'restored'" class="cd-muted">{{ t("已还原", "Restored") }}</span>
                <span v-else-if="item.item_status === 'moving' || item.item_status === 'verified'" class="cd-error"
                  :title="item.vault_path">{{ t("转存中断", "Interrupted") }}</span>
                <span v-else-if="item.item_status === 'move_failed'" class="cd-muted">{{ t("移入失败", "Transfer failed") }}</span>
                <span v-if="session.status === 'active' && item.item_status === 'quarantined'" class="cd-control-row">
                  <button v-if="!item.is_dir" class="cd-button cd-button-quiet" :disabled="busy"
                    @click="previewVaultItem(session, item)">
                    {{ t("预览", "Preview") }}
                  </button>
                  <button class="cd-button cd-button-outline cd-button-sm" :disabled="busy" @click="restore(session.session_id, [item.id])">
                    {{ t("还原", "Restore") }}
                  </button>
                  <button class="cd-button cd-button-quiet" :disabled="busy"
                    :title="t('在原目录用新名称还原，保留文件扩展名', 'Restore beside the original with its extension')"
                    @click="restore(session.session_id, undefined, item.id)">
                    {{ t("另存", "Restore beside original") }}
                  </button>
                </span>
              </li>
            </ul>
          </div>
        </article>
      </div>
    </template>

    <template v-else>
      <div v-if="selection.size" class="cd-control-row recycle-summary">
        <button class="cd-button cd-button-outline cd-error ml-auto" :disabled="busy || loading"
          @click="openConfirmation({kind:'recycle', paths:[...selection]})">{{ t("彻底删除", "Delete") }} · {{ selectedEntries.length }}</button>
      </div>
      <table v-if="filteredEntries.length" class="cd-data-table">
        <thead><tr><th class="recycle-check">
          <input
            type="checkbox"
            :aria-label="t('全选回收站项目', 'Select all Recycle Bin items')"
            :checked="allFilteredRecycleSelected"
            :indeterminate="selectedEntries.length > 0 && !allFilteredRecycleSelected"
            :disabled="busy"
            @change="toggleAllFilteredRecycle(($event.target as HTMLInputElement).checked)"
          />
        </th>
          <th>{{ t("原始路径", "Original path") }}</th><th class="cd-number">{{ t("大小", "Size") }}</th></tr></thead>
        <tbody><tr
          v-for="entry in filteredEntries"
          :key="entry.index_path"
          @contextmenu="openPathMenu($event, entry.original_path)"
        >
          <td><input type="checkbox" :aria-label="entry.original_path" :checked="selection.has(entry.index_path)" :disabled="busy"
            @change="toggleEntry(entry.index_path)" /></td>
          <td :title="entry.original_path"><span class="recovery-file break-all">
            <strong>{{ fileLabel(entry.original_path) }}</strong>
            <small>{{ parentFolder(entry.original_path) }} · {{ formatTime(entry.deleted_at) }}</small>
          </span></td>
          <td class="cd-number">{{ formatBytes(entry.original_size_bytes) }}</td>
        </tr></tbody>
      </table>
      <div v-else class="cd-empty">
        <Icon name="trash" :size="23" />
        <span>{{ loading ? t("读取回收站…", "Loading…") : t("无匹配项", "No matching items") }}</span>
      </div>
    </template>

    <dialog ref="dialog" class="cd-dialog cd-confirm-dialog" data-tone="danger" aria-labelledby="recovery-dialog-title"
      @cancel="busy && $event.preventDefault()" @close="confirmation = null">
      <div v-if="confirmation" class="cd-confirm-card">
        <div class="cd-confirm-header">
          <span class="cd-confirm-badge" data-tone="danger" aria-hidden="true">
            <Icon name="trash" :size="16" />
          </span>
          <h2 id="recovery-dialog-title" class="cd-confirm-title">{{ t("永久删除", "Permanently delete") }}</h2>
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-icon cd-confirm-close"
            :aria-label="t('关闭', 'Close')"
            :disabled="busy"
            @click="dialog?.close()"
          >
            <Icon name="x" :size="15" />
          </button>
        </div>
        <div class="cd-confirm-body">
          <p class="cd-confirm-message">{{ confirmation.kind === "vault"
            ? t("彻底删除该隔离批次（" + formatBytes(confirmation.session.total_bytes) + "）后不可还原。",
              "Permanently deleting this vault batch (" + formatBytes(confirmation.session.total_bytes) + ") cannot be undone.")
            : t("永久删除 " + confirmation.paths.length + " 个回收站项目？",
              "Permanently delete " + confirmation.paths.length + " Recycle Bin items?") }}</p>
          <div v-if="confirmation.kind === 'vault' && inCooldown(confirmation.session)" class="cd-confirm-warning" data-tone="danger" role="note">
            <Icon name="alert" :size="14" />
            <span>{{ t("尚在冷却期内，确认后将立即永久删除。", "Still in retention period; confirming deletes permanently.") }}</span>
          </div>
          <p v-if="error" class="cd-error text-xs break-all" role="alert">{{ error }}</p>
        </div>
        <div class="cd-confirm-footer">
          <button autofocus class="cd-button cd-button-outline" :disabled="busy" @click="dialog?.close()">{{ t("取消", "Cancel") }}</button>
          <button class="cd-button cd-button-danger" :disabled="busy" @click="purge">{{ busy ? t("删除中…", "Deleting…") : t("确认删除", "Delete permanently") }}</button>
        </div>
      </div>
    </dialog>
  </section>
</template>
