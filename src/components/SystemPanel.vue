<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import {
  aiProcessesState,
  aiStartupState,
  aiSystemSubTab,
  toMiB,
  type AiContextItem,
  type AiLocalItemMeta,
} from "../aiContext";
import HardwarePanel from "./HardwarePanel.vue";
import Icon from "./Icon.vue";

type View = "processes" | "startup" | "device";
type Sort = "cpu_percent" | "memory_bytes" | "io_bytes_per_second";
type StartupSort = "name" | "enabled" | "can_toggle";
interface ProcessRow {
  pid: number;
  parent_pid: number;
  threads: number;
  name: string;
  path: string | null;
  started_at: string | null;
  can_terminate: boolean;
  can_restart?: boolean;
  memory_bytes: number | null;
  cpu_percent: number | null;
  io_bytes_per_second: number | null;
}
interface StartupRow {
  name: string;
  command: string;
  source: string;
  scope: "user" | "machine";
  enabled: boolean | null;
  can_toggle: boolean;
}

const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
const view = ref<View>("processes");
const sort = ref<Sort>("cpu_percent");
const ascending = ref(false);
const startupSort = ref<StartupSort | null>(null);
const startupAsc = ref(true);
const query = ref("");
const processes = ref<ProcessRow[]>([]);
const startup = ref<StartupRow[]>([]);
const loading = ref(true);
const error = ref("");
const details = ref<number | null>(null);
const menu = ref<{ row: ProcessRow; x: number; y: number } | null>(null);
const pendingProcessAction = ref<{ row: ProcessRow; kind: "terminate" | "restart" } | null>(null);
const actionBusy = ref(false);
const actionError = ref("");
const page = ref(1);
const pageSize = 40;
let request = 0;
let timer: number | undefined;
let disposed = false;

const filteredProcesses = computed(() => {
  const term = query.value.trim().toLowerCase();
  return processes.value.filter((row) => !term || String(row.pid) === term
    || row.name.toLowerCase().includes(term) || row.path?.toLowerCase().includes(term))
    .sort((a, b) => {
      const left = a[sort.value];
      const right = b[sort.value];
      if (left === null || right === null) return Number(left === null) - Number(right === null) || a.name.localeCompare(b.name);
      return (ascending.value ? left - right : right - left) || a.name.localeCompare(b.name);
    });
});
const pages = computed(() => Math.max(1, Math.ceil(filteredProcesses.value.length / pageSize)));
const visibleProcesses = computed(() => filteredProcesses.value.slice((page.value - 1) * pageSize, page.value * pageSize));
const filteredStartup = computed(() => {
  const term = query.value.trim().toLowerCase();
  const rows = startup.value.filter((row) =>
    [row.name, row.command, row.source].some((value) => value.toLowerCase().includes(term))
  );
  const col = startupSort.value;
  if (!col) return rows;
  const dir = startupAsc.value ? 1 : -1;
  const enabledRank = (row: StartupRow) => (row.enabled === true ? 2 : row.enabled === false ? 1 : 0);
  const actionRank = (row: StartupRow) => (row.can_toggle ? 1 : 0);
  return [...rows].sort((a, b) => {
    const diff =
      col === "name"
        ? a.name.localeCompare(b.name)
        : col === "enabled"
          ? enabledRank(a) - enabledRank(b)
          : actionRank(a) - actionRank(b);
    return diff * dir || a.name.localeCompare(b.name);
  });
});
watch([query, sort, ascending], () => { page.value = 1; });
watch(pages, (count) => { page.value = Math.min(page.value, count); });

function changeSort(column: Sort) {
  if (sort.value === column) ascending.value = !ascending.value;
  else {
    sort.value = column;
    ascending.value = false;
  }
}

function changeStartupSort(column: StartupSort) {
  if (startupSort.value === column) startupAsc.value = !startupAsc.value;
  else {
    startupSort.value = column;
    startupAsc.value = column === "name";
  }
}

function stop() {
  ++request;
  window.clearTimeout(timer);
}

async function collect() {
  if (disposed) return;
  stop();
  const current = request;
  const tab = view.value;
  if (tab === "device") return;
  loading.value = tab === "processes" ? processes.value.length === 0 : startup.value.length === 0;
  error.value = "";
  try {
    if (tab === "startup") {
      const rows = await invoke<StartupRow[]>("get_startup_items");
      if (current === request) startup.value = rows;
    } else {
      const rows = await invoke<ProcessRow[]>("get_process_details");
      if (current === request) processes.value = rows;
    }
  } catch (e) {
    if (current === request) error.value = String(e);
  } finally {
    if (current === request) {
      loading.value = false;
      timer = window.setTimeout(collect, tab === "processes" ? 2500 : 10000);
    }
  }
}

watch(view, (next) => {
  aiSystemSubTab.value = next;
  query.value = "";
  menu.value = null;
  pendingProcessAction.value = null;
  actionError.value = "";
  details.value = null;
  void collect();
}, { immediate: true });

watch(
  [filteredProcesses, sort, () => props.locale],
  () => {
    const list = filteredProcesses.value;
    if (!list.length) {
      aiProcessesState.value = null;
      return;
    }
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    const top = list.slice(0, 14);
    top.forEach((row, idx) => {
      const id = idx + 1;
      const cpu = row.cpu_percent !== null ? `${row.cpu_percent.toFixed(1)}%` : "—";
      const io = row.io_bytes_per_second !== null ? `${formatBytes(row.io_bytes_per_second)}/s` : "—";
      const mem = row.memory_bytes !== null ? formatBytes(row.memory_bytes) : "—";
      items.push({
        id,
        label: row.name || "unknown",
        category: "process",
        size_mib: row.memory_bytes !== null ? toMiB(row.memory_bytes) : undefined,
        count: row.threads,
        risk_tag: row.can_terminate ? "user_terminable" : "system_protected",
        detail: `CPU ${cpu} · I/O ${io}`,
      });
      localMeta[id] = {
        title: `${row.name || "—"} (PID ${row.pid})`,
        subtitle: row.path ?? undefined,
        localPath: row.path ?? undefined,
        metricText: sort.value === "cpu_percent" ? cpu : sort.value === "io_bytes_per_second" ? io : mem,
      };
    });
    const sortLabel =
      sort.value === "cpu_percent"
        ? "CPU"
        : sort.value === "memory_bytes"
          ? t("工作集", "Memory")
          : "I/O";
    const totalMem = list.reduce((s, r) => s + (r.memory_bytes ?? 0), 0);
    aiProcessesState.value = {
      fingerprint: `${list.length}:${sort.value}:${top.slice(0, 5).map((r) => r.name).join(",")}:${props.locale}`,
      summaryMetrics: [
        { key: t("进程总数", "Processes"), value: String(list.length) },
        { key: t("排序依据", "Sorted by"), value: sortLabel },
        { key: t("工作集总计", "Working set"), value: formatBytes(totalMem) },
      ],
      items,
      localMeta,
    };
  },
  { immediate: true }
);

watch(
  [filteredStartup, () => props.locale],
  () => {
    const list = filteredStartup.value;
    if (!list.length) {
      aiStartupState.value = null;
      return;
    }
    const enabledCount = list.filter((r) => r.enabled === true).length;
    const toggleableCount = list.filter((r) => r.can_toggle).length;
    const prioritized = [...list]
      .sort((a, b) => Number(b.enabled === true) - Number(a.enabled === true) || Number(b.can_toggle) - Number(a.can_toggle))
      .slice(0, 14);
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    prioritized.forEach((row, idx) => {
      const id = idx + 1;
      const stateText =
        row.enabled === true
          ? t("已启用", "Enabled")
          : row.enabled === false
            ? t("已停用", "Disabled")
            : t("未记录", "Unrecorded");
      items.push({
        id,
        label: row.name,
        category: row.scope === "user" ? "startup_user" : "startup_machine",
        risk_tag: row.enabled === true ? "enabled" : row.enabled === false ? "disabled" : "unknown",
        detail: `${row.scope} · ${row.can_toggle ? "toggleable" : "read_only"}`,
      });
      localMeta[id] = {
        title: row.name,
        subtitle: row.scope === "user" ? t("当前用户", "Current user") : t("全机", "Machine"),
        metricText: stateText,
      };
    });
    aiStartupState.value = {
      fingerprint: `${list.length}:${enabledCount}:${toggleableCount}:${props.locale}`,
      summaryMetrics: [
        { key: t("启动项总数", "Total"), value: String(list.length) },
        { key: t("已启用", "Enabled"), value: String(enabledCount) },
        { key: t("可切换", "Toggleable"), value: String(toggleableCount) },
      ],
      items,
      localMeta,
    };
  },
  { immediate: true }
);
onUnmounted(() => {
  disposed = true;
  stop();
});

function openProcessMenu(event: MouseEvent, row: ProcessRow) {
  if (actionBusy.value) return;
  const anchor = (event.currentTarget as HTMLElement).getBoundingClientRect();
  menu.value = {
    row,
    x: Math.max(6, Math.min(event.clientX || anchor.left, window.innerWidth - 190)),
    y: Math.max(6, Math.min(event.clientY || anchor.bottom, window.innerHeight - 105)),
  };
}

async function actOnProcess(row: ProcessRow, terminate: boolean) {
  if (!row.started_at || actionBusy.value) return;
  menu.value = null;
  pendingProcessAction.value = null;
  actionError.value = "";
  actionBusy.value = true;
  try {
    await invoke("process_action", { pid: row.pid, startedAt: row.started_at, terminate });
    if (terminate) await collect();
  } catch (e) {
    actionError.value = String(e);
  } finally {
    actionBusy.value = false;
  }
}

async function restartProcess(row: ProcessRow) {
  if (!row.started_at || !row.can_restart || actionBusy.value) return;
  menu.value = null;
  pendingProcessAction.value = null;
  actionError.value = "";
  actionBusy.value = true;
  try {
    await invoke("restart_process", { pid: row.pid, startedAt: row.started_at });
    await collect();
  } catch (e) {
    actionError.value = String(e);
  } finally {
    actionBusy.value = false;
  }
}

async function toggleStartup(row: StartupRow) {
  if (!row.can_toggle || row.enabled === null || actionBusy.value) return;
  actionError.value = "";
  actionBusy.value = true;
  try {
    await invoke("set_startup_enabled", {
      name: row.name, source: row.source, command: row.command, expected: row.enabled,
    });
  } catch (e) {
    actionError.value = String(e);
  } finally {
    await collect();
    actionBusy.value = false;
  }
}
</script>

<template>
  <div>
    <div class="sys-tab-bar cd-workspace-tabs">
      <nav class="cd-tabs sys-tabs" :aria-label="t('系统信息分区', 'System information sections')">
        <button :aria-pressed="view === 'processes'" @click="view = 'processes'">{{ t("进程", "Processes") }}</button>
        <button :aria-pressed="view === 'startup'" @click="view = 'startup'">{{ t("启动项", "Startup") }}</button>
        <button :aria-pressed="view === 'device'" @click="view = 'device'">{{ t("设备", "Device") }}</button>
      </nav>
      <div v-if="view !== 'device'" class="sys-tab-tools">
        <span class="cd-muted text-xs whitespace-nowrap cd-number">
          {{ view === "processes" ? filteredProcesses.length : filteredStartup.length }} {{ t("项", "items") }}
        </span>
        <label class="cd-search cd-search-sm sys-search">
          <Icon name="search" :size="14" />
          <input
            v-model="query"
            type="search"
            :aria-label="t('筛选', 'Filter')"
            :placeholder="view === 'processes' ? t('进程名、PID 或路径', 'Name, PID or path') : t('名称、命令或位置', 'Name, command or location')"
          />
        </label>
      </div>
    </div>
    <HardwarePanel v-if="view === 'device'" :locale="locale" />
    <template v-else>
      <p v-if="error" class="py-2 text-xs" style="color: var(--cd-danger-ink)" role="alert">{{ error }}</p>
      <p v-if="actionError" class="cd-inline-note cd-error" role="alert">{{ actionError }}</p>
      <div v-if="pendingProcessAction" class="cd-inline-note mb-3" role="alert">
        <span class="min-w-0 flex-1">
          {{
            pendingProcessAction.kind === "restart"
              ? t(
                  `重新启动 ${pendingProcessAction.row.name}（PID ${pendingProcessAction.row.pid}）？桌面任务栏或对应界面将短暂刷新。`,
                  `Restart ${pendingProcessAction.row.name} (PID ${pendingProcessAction.row.pid})? Taskbar or shell UI will briefly refresh.`
                )
              : t(
                  `结束 ${pendingProcessAction.row.name}（PID ${pendingProcessAction.row.pid}）？未保存的内容可能丢失。`,
                  `End ${pendingProcessAction.row.name} (PID ${pendingProcessAction.row.pid})? Unsaved work may be lost.`
                )
          }}
        </span>
        <div class="flex items-center gap-2 shrink-0">
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-sm"
            :disabled="actionBusy"
            @click="pendingProcessAction = null"
          >
            {{ t("取消", "Cancel") }}
          </button>
          <button
            v-if="pendingProcessAction.kind === 'restart'"
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="actionBusy"
            @click="restartProcess(pendingProcessAction.row)"
          >
            {{ actionBusy ? t("重启中…", "Restarting…") : t("重新启动", "Restart") }}
          </button>
          <button
            v-else
            type="button"
            class="cd-button cd-button-danger cd-button-sm"
            :disabled="actionBusy"
            @click="actOnProcess(pendingProcessAction.row, true)"
          >
            {{ actionBusy ? t("结束中…", "Ending…") : t("结束进程", "End process") }}
          </button>
        </div>
      </div>
      <div v-if="menu" class="cd-process-menu-layer" @click="$event.target === $event.currentTarget && (menu = null)" @keydown="$event.key === 'Escape' && (menu = null)">
          <div class="cd-menu-panel cd-process-menu" :style="{ left: menu.x + 'px', top: menu.y + 'px' }">
            <button class="cd-nav-item" :disabled="!menu.row.path || !menu.row.started_at" @click="actOnProcess(menu.row, false)">
              <Icon name="folder" :size="14" />{{ t("文件位置", "File location") }}
            </button>
            <button
              v-if="menu.row.can_restart"
              class="cd-nav-item"
              :disabled="!menu.row.started_at"
              @click="pendingProcessAction = { row: menu.row, kind: 'restart' }; menu = null"
            >
              <Icon name="refresh" :size="14" />{{ t("重新启动", "Restart") }}
            </button>
            <button
              v-else
              class="cd-nav-item"
              :disabled="!menu.row.can_terminate"
              @click="pendingProcessAction = { row: menu.row, kind: 'terminate' }; menu = null"
            >
              <Icon name="x" :size="14" />{{ t("结束进程", "End process") }}
            </button>
          </div>
        </div>
      <p v-if="loading" class="py-3 text-xs" role="status">{{ t("正在读取…", "Loading…") }}</p>
      <p v-else-if="view === 'processes' && !visibleProcesses.length || view === 'startup' && !filteredStartup.length" class="py-3 text-xs">
        {{ t("没有匹配的记录", "No matching records") }}
      </p>
      <template v-if="view === 'processes' && visibleProcesses.length">
        <table class="cd-data-table">
          <thead><tr>
            <th>{{ t("进程", "Process") }}</th><th>PID</th>
            <th v-for="[column, zh, en] in ([['cpu_percent', 'CPU', 'CPU'], ['memory_bytes', '工作集', 'Working set'], ['io_bytes_per_second', 'I/O', 'I/O']] as const)"
              :key="column" class="cd-number" :aria-sort="sort === column ? (ascending ? 'ascending' : 'descending') : 'none'">
              <button @click="changeSort(column)">{{ t(zh, en) }}{{ sort === column ? (ascending ? " ↑" : " ↓") : "" }}</button>
            </th>
            <th class="sr-only">{{ t("操作", "Actions") }}</th>
          </tr></thead>
          <tbody>
            <template v-for="row in visibleProcesses" :key="row.pid">
              <tr @contextmenu="$event.preventDefault(); openProcessMenu($event, row)">
                <td><button class="font-medium text-left hover:underline" :aria-expanded="details === row.pid" @click="details = details === row.pid ? null : row.pid">{{ row.name || "—" }}</button></td>
                <td>{{ row.pid }}</td>
                <td class="cd-number">{{ row.cpu_percent === null ? "—" : row.cpu_percent.toFixed(1) + "%" }}</td>
                <td class="cd-number">{{ row.memory_bytes === null ? "—" : formatBytes(row.memory_bytes) }}</td>
                <td class="cd-number">{{ row.io_bytes_per_second === null ? "—" : formatBytes(row.io_bytes_per_second) + "/s" }}</td>
                <td><button class="cd-button cd-button-quiet cd-button-icon-sm" :aria-label="t(`${row.name} 的操作`, `Actions for ${row.name}`)"
                  @click="openProcessMenu($event, row)"><Icon name="chevron-down" :size="13" /></button></td>
              </tr>
              <tr v-if="details === row.pid"><td colspan="6" class="break-all" style="color: var(--cd-ink-2)">
                {{ t("父进程 PID", "Parent PID") }} {{ row.parent_pid }} · {{ t("线程", "Threads") }} {{ row.threads }} · {{ row.path ?? t("路径不可读", "Path unavailable") }}
              </td></tr>
            </template>
          </tbody>
        </table>
        <div v-if="pages > 1" class="flex justify-end items-center gap-3 mt-3 text-xs">
          <button class="cd-field" :disabled="page === 1" @click="page--">{{ t("上一页", "Previous") }}</button>
          <span>{{ page }} / {{ pages }}</span>
          <button class="cd-field" :disabled="page >= pages" @click="page++">{{ t("下一页", "Next") }}</button>
        </div>
      </template>
      <template v-if="view === 'startup'">
        <p class="mb-3 text-xs" style="color: var(--cd-ink-2)">{{ t("第三方 Run 项可切换，下次登录生效；全机项需管理员权限。", "Third-party Run items apply on next sign-in. Machine entries need admin.") }}</p>
        <table v-if="filteredStartup.length" class="cd-data-table startup-table">
          <colgroup>
            <col class="startup-name-col" />
            <col class="startup-state-col" />
            <col />
            <col class="startup-action-col" />
          </colgroup>
          <thead>
            <tr>
              <th :aria-sort="startupSort === 'name' ? (startupAsc ? 'ascending' : 'descending') : 'none'">
                <button type="button" class="startup-sort-btn" @click="changeStartupSort('name')">
                  {{ t("名称", "Name") }}{{ startupSort === "name" ? (startupAsc ? " ↑" : " ↓") : "" }}
                </button>
              </th>
              <th class="startup-state-cell" :aria-sort="startupSort === 'enabled' ? (startupAsc ? 'ascending' : 'descending') : 'none'">
                <button type="button" class="startup-sort-btn" @click="changeStartupSort('enabled')">
                  {{ t("状态", "State") }}{{ startupSort === "enabled" ? (startupAsc ? " ↑" : " ↓") : "" }}
                </button>
              </th>
              <th>{{ t("命令与来源", "Command and source") }}</th>
              <th class="startup-action-cell" :aria-sort="startupSort === 'can_toggle' ? (startupAsc ? 'ascending' : 'descending') : 'none'">
                <button type="button" class="startup-sort-btn startup-sort-btn-center" @click="changeStartupSort('can_toggle')">
                  {{ t("操作", "Action") }}{{ startupSort === "can_toggle" ? (startupAsc ? " ↑" : " ↓") : "" }}
                </button>
              </th>
            </tr>
          </thead>
          <tbody><tr v-for="row in filteredStartup" :key="row.source + '\\' + row.name">
            <td class="startup-name-cell"><div class="break-all" :title="row.name">{{ row.name }}</div><div class="mt-0.5" style="color: var(--cd-ink-3)">{{ row.scope === "user" ? t("当前用户", "Current user") : t("全机", "Machine") }}</div></td>
            <td class="whitespace-nowrap startup-state-cell">{{ row.enabled === null ? t("未记录", "Unrecorded") : row.enabled ? t("已启用", "Enabled") : t("已停用", "Disabled") }}</td>
            <td class="break-all"><div>{{ row.command }}</div><div class="mt-1" style="color: var(--cd-ink-3)">{{ row.source }}</div></td>
            <td class="whitespace-nowrap startup-action-cell">
              <button v-if="row.can_toggle" type="button" class="cd-button cd-button-quiet cd-button-sm startup-action-slot" :disabled="actionBusy" @click="toggleStartup(row)">
                {{ row.enabled ? t("停用", "Disable") : t("启用", "Enable") }}
              </button>
              <span v-else class="cd-muted startup-action-slot startup-readonly">{{ t("只读", "Read-only") }}</span>
            </td>
          </tr></tbody>
        </table>
      </template>
    </template>
  </div>
</template>
