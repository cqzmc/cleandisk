<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu, requestConfirm } from "../uiFeedback";
import { cleanupError } from "../checkedCleanup";
import {
  aiSpecialistsState,
  toMiB,
  type AiContextItem,
  type AiContextMetric,
  type AiLocalItemMeta,
} from "../aiContext";
import Icon from "./Icon.vue";
import InlineCleanPanel from "./InlineCleanPanel.vue";
import VhdxCompactPanel from "./VhdxCompactPanel.vue";
import type {
  CandidateMatch,
  ImAppSummary,
  ImStorageAudit,
  OrphanCandidate,
  OrphanConfidence,
  OrphanScanReport,
  PlanExecutionResult,
  QuarantineReport,
  VaultMode,
  VolumeInfo,
} from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  volumes: VolumeInfo[];
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  crossDriveFallback: string;
  refreshSeq?: number;
}>();

const emit = defineEmits<{
  "clean-im-cache": [
    payload: { label: string; dirs: string[]; bytes: number; requiredProcesses: string[] },
  ];
  "relocate-path": [path: string];
  "open-recovery": [result: PlanExecutionResult];
  "refresh-overview": [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

// --- Section 2: Docker Engine Summary (shown alongside VHDX only when Docker is running) ---
type DockerUsage = { category: string; size: string; count: string; active: string };
const dockerUsage = ref<DockerUsage[] | null>(null);

async function loadDockerUsage() {
  try {
    dockerUsage.value = await invoke<DockerUsage[]>("inspect_docker_usage");
  } catch {
    dockerUsage.value = null;
  }
}

function dockerCategoryLabel(category: string): string {
  const map: Record<string, string> = {
    Images: "镜像",
    Containers: "容器",
    "Local Volumes": "本地数据卷",
    "Build Cache": "构建缓存",
  };
  return props.locale === "zh" ? map[category] ?? category : category;
}

onMounted(() => {
  void loadDockerUsage();
});

// --- Section 1: IM Storage Audit ---
const imAudit = ref<ImStorageAudit | null>(null);
const loadingIm = ref(false);
const imError = ref("");

async function scanImStorage() {
  if (loadingIm.value) return;
  loadingIm.value = true;
  imError.value = "";
  try {
    imAudit.value = await invoke<ImStorageAudit>("inspect_im_storage_audit");
  } catch (e) {
    imError.value = String(e);
  } finally {
    loadingIm.value = false;
  }
}

watch(
  () => props.refreshSeq,
  (seq, prev) => {
    if (seq && seq !== prev && imAudit.value) {
      void scanImStorage();
    }
  }
);

function imProcessesFor(appId: string): string[] {
  switch (appId) {
    case "wechat":
      return ["WeChat.exe"];
    case "xwechat":
      return ["Weixin.exe", "WeChat.exe"];
    case "wxwork":
      return ["WXWork.exe"];
    case "ntqq":
      return ["QQ.exe"];
    case "dingtalk":
      return ["DingTalk.exe"];
    case "feishu":
      return ["Lark.exe", "Feishu.exe"];
    default:
      return [];
  }
}

const expandedImAppKey = ref<string | null>(null);

function imAppRowKey(app: ImAppSummary): string {
  return app.app_id + app.root_path;
}

function buildImAppCandidates(app: ImAppSummary): CandidateMatch[] {
  const label = props.locale === "zh" ? app.app_name_zh : app.app_name_en;
  return [
    {
      rule_id: "im.pure_cache",
      exclude_patterns: [],
      pack_id: "im-specialist",
      name_en: `${label} Runtime Cache`,
      name_zh: `${label} 运行缓存`,
      tier: "L4",
      category: "desktop_app",
      action: "quarantine",
      rebuild_cost: "instant",
      matched_paths: app.pure_cache_dirs,
      eligible_bytes: app.pure_cache_bytes,
      eligible_files: 0,
      min_age_minutes: null,
      min_age_days: null,
      need_admin: false,
      guard_eligible: false,
      opt_in_only: false,
      required_closed_processes: imProcessesFor(app.app_id),
      description_en: "Pure runtime cache and temp files; chat databases remain L0 protected.",
      description_zh: "纯运行缓存与临时目录，聊天记录库受 L0 永久保护。",
    },
  ];
}

function requestCleanImAppCache(app: ImAppSummary) {
  if (!app.pure_cache_dirs.length) return;
  if (app.pure_cache_dirs.length <= 3) {
    const key = imAppRowKey(app);
    expandedImAppKey.value = expandedImAppKey.value === key ? null : key;
    return;
  }
  expandedImAppKey.value = null;
  emit("clean-im-cache", {
    label: props.locale === "zh" ? app.app_name_zh : app.app_name_en,
    dirs: app.pure_cache_dirs,
    bytes: app.pure_cache_bytes,
    requiredProcesses: imProcessesFor(app.app_id),
  });
}

function onInlineImExecuted() {
  emit("refresh-overview");
}

function closeInlineIm(refreshAfter = false) {
  expandedImAppKey.value = null;
  if (refreshAfter && imAudit.value) {
    void scanImStorage();
  }
}

function requestCleanAllImCaches() {
  if (!imAudit.value) return;
  const dirs = [...new Set(imAudit.value.apps.flatMap((a) => a.pure_cache_dirs))];
  if (!dirs.length) return;
  const procs = [...new Set(imAudit.value.apps.flatMap((a) => imProcessesFor(a.app_id)))];
  emit("clean-im-cache", {
    label: t("全部通讯应用", "All messaging apps"),
    dirs,
    bytes: imAudit.value.total_pure_cache_bytes,
    requiredProcesses: procs,
  });
}

// --- Section 2: Orphaned Leftovers Detector ---
const orphanReport = ref<OrphanScanReport | null>(null);
const loadingOrphans = ref(false);
const orphanError = ref("");
const confidenceFilter = ref<"all" | OrphanConfidence>("all");
const selectedOrphanPaths = ref<Set<string>>(new Set());
const quarantining = ref(false);
const checkingOrphans = ref(false);
let disposed = false;
onUnmounted(() => { disposed = true; });
const rollingBack = ref(false);
const quarantineResult = ref<QuarantineReport | null>(null);
const rollbackNotice = ref("");

const visibleOrphans = computed(() => {
  const list = orphanReport.value?.candidates ?? [];
  if (confidenceFilter.value === "all") return list;
  return list.filter((c) => c.confidence === confidenceFilter.value);
});

const selectedOrphans = computed(() =>
  (orphanReport.value?.candidates ?? []).filter((c) => selectedOrphanPaths.value.has(c.path))
);

const selectedOrphanBytes = computed(() =>
  selectedOrphans.value.reduce((s, c) => s + c.size_bytes, 0)
);

async function scanOrphans() {
  if (loadingOrphans.value || quarantining.value) return;
  loadingOrphans.value = true;
  orphanError.value = "";
  quarantineResult.value = null;
  rollbackNotice.value = "";
  selectedOrphanPaths.value = new Set();
  try {
    const res = await invoke<OrphanScanReport>("scan_orphaned_leftovers", {
      includeReview: true,
    });
    orphanReport.value = res;
    // Never auto-select Review tier; user explicitly opts in even for High tier
  } catch (e) {
    orphanError.value = String(e);
  } finally {
    loadingOrphans.value = false;
  }
}

function toggleOrphan(path: string) {
  const next = new Set(selectedOrphanPaths.value);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  selectedOrphanPaths.value = next;
}

function selectAllHighConfidence() {
  const next = new Set(selectedOrphanPaths.value);
  for (const c of orphanReport.value?.candidates ?? []) {
    if (c.confidence === "high") next.add(c.path);
  }
  selectedOrphanPaths.value = next;
}

function selectAllVisibleOrphans() {
  const next = new Set(selectedOrphanPaths.value);
  for (const c of visibleOrphans.value) {
    next.add(c.path);
  }
  selectedOrphanPaths.value = next;
}

function kindLabel(c: OrphanCandidate): string {
  if (c.kind === "ide_workspace") return t("失效工作区", "Obsolete workspace");
  if (c.kind === "jetbrains_old_version") return t("旧版配置目录", "Legacy version");
  if (c.kind === "orphaned_updater") return t("残留更新器", "Orphaned updater");
  return t("未关联目录", "Unassociated folder");
}

async function isolateSelectedOrphans() {
  if (!selectedOrphans.value.length || quarantining.value) return;
  const effectiveCooling = Math.max(72, props.defaultCoolingHours || 72);
  const track = props.defaultTrack === "cross_volume" ? "cross_volume" : "same_volume";
  const request = {
    items: selectedOrphans.value.map((c) => ({ kind: c.kind, path: c.path })),
    track_mode: track,
    cross_vault_drive: track === "cross_volume" ? props.crossDriveFallback : null,
    cooling_hours: effectiveCooling,
  };
  quarantining.value = true;
  checkingOrphans.value = true;
  orphanError.value = "";
  quarantineResult.value = null;
  rollbackNotice.value = "";
  try {
    const preview = await invoke<{ preflight_token: string; eligible: number; skipped: number; bytes: number }>(
      "quarantine_orphaned_leftovers", { request: { ...request, dry_run: true, expected_preflight: null } }
    );
    if (disposed) return;
    if (!preview.preflight_token || !preview.eligible) {
      throw new Error(t("未能核实残留范围，请重新检查。", "Could not verify leftovers. Rescan."));
    }
    const target = request.cross_vault_drive || t("同盘隔离区", "same-drive vault");
    const ok = await requestConfirm({
      title: t("移入安全隔离区", "Move to Quarantine Vault"),
      message: t(
        `将 ${preview.eligible} 个目录（${formatBytes(preview.bytes)}）移入${target}，跳过 ${preview.skipped} 项。冷却期 ${effectiveCooling} 小时，可在恢复中心还原。`,
        `Move ${preview.eligible} folder(s) (${formatBytes(preview.bytes)}) to ${target}, skipping ${preview.skipped}. Restore in Recovery Center during the ${effectiveCooling}h cooling period.`
      ),
      confirmText: t("确认隔离", "Quarantine"),
      cancelText: t("取消", "Cancel"),
      tone: "primary",
      icon: "archive",
    });
    if (!ok || disposed) return;
    checkingOrphans.value = false;
    const res = await invoke<QuarantineReport>("quarantine_orphaned_leftovers", {
      request: { ...request, dry_run: false, expected_preflight: preview.preflight_token },
    });
    quarantineResult.value = res;
    if (res.moved_items === request.items.length && orphanReport.value) {
      const movedSet = new Set(request.items.map((item) => item.path));
      const remaining = orphanReport.value.candidates.filter((c) => !movedSet.has(c.path));
      orphanReport.value = {
        ...orphanReport.value,
        candidates: remaining,
        high_confidence_bytes: remaining
          .filter((c) => c.confidence === "high")
          .reduce((s, c) => s + c.size_bytes, 0),
        review_bytes: remaining
          .filter((c) => c.confidence === "review")
          .reduce((s, c) => s + c.size_bytes, 0),
      };
      selectedOrphanPaths.value = new Set();
    } else if (res.moved_items > 0) {
      selectedOrphanPaths.value = new Set();
      orphanReport.value = null;
      orphanError.value = t("部分目录已隔离，请重新扫描核对其余目录。", "Some folders were isolated. Rescan to verify the rest.");
    }
  } catch (e) {
    orphanError.value = cleanupError(e, props.locale);
  } finally {
    checkingOrphans.value = false;
    quarantining.value = false;
  }
}

async function restoreLastOrphanSession() {
  if (!quarantineResult.value || rollingBack.value || rollbackNotice.value) return;
  rollingBack.value = true;
  orphanError.value = "";
  try {
    const rb = await invoke<{ restored_items: number; failed_items: number }>(
      "rollback_vault_session",
      {
        sessionId: quarantineResult.value.session_id,
        itemIds: null,
      }
    );
    rollbackNotice.value = t(
      `已还原 ${rb.restored_items} 个目录${rb.failed_items ? `（失败 ${rb.failed_items}）` : ""}`,
      `Restored ${rb.restored_items} folder(s)${rb.failed_items ? ` (${rb.failed_items} failed)` : ""}`
    );
  } catch (e) {
    orphanError.value = String(e);
  } finally {
    rollingBack.value = false;
  }
}

watch(
  [imAudit, orphanReport, () => props.locale],
  () => {
    const im = imAudit.value;
    const orp = orphanReport.value;
    if (!im && !orp) {
      aiSpecialistsState.value = null;
      return;
    }
    const summaryMetrics: AiContextMetric[] = [];
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    let id = 1;

    if (im) {
      summaryMetrics.push(
        { key: t("聊天库 (L0)", "Chat DB (L0)"), value: formatBytes(im.total_protected_db_bytes) },
        { key: t("IM 附件", "IM attachments"), value: formatBytes(im.total_attachment_bytes) },
        { key: t("IM 缓存", "IM cache"), value: formatBytes(im.total_pure_cache_bytes) }
      );
      for (const app of im.apps.slice(0, 6)) {
        const name = props.locale === "zh" ? app.app_name_zh : app.app_name_en;
        const reclaimable = app.attachment_bytes + app.pure_cache_bytes;
        const itemId = id++;
        items.push({
          id: itemId,
          label: name,
          category: "im_storage",
          size_mib: toMiB(reclaimable),
          risk_tag: app.is_on_system_drive ? "system_drive" : "non_system_drive",
          detail: `L0 DB ${toMiB(app.chat_db_protected_bytes)} MB · att ${toMiB(app.attachment_bytes)} MB · cache ${toMiB(app.pure_cache_bytes)} MB`,
        });
        localMeta[itemId] = {
          title: name,
          subtitle: app.root_path,
          localPath: app.root_path,
          metricText: formatBytes(reclaimable),
        };
      }
    }

    if (orp) {
      const highCount = orp.candidates.filter((c) => c.confidence === "high").length;
      const reviewCount = orp.candidates.filter((c) => c.confidence === "review").length;
      summaryMetrics.push(
        { key: t("高置信残留", "High-conf residual"), value: `${highCount} · ${formatBytes(orp.high_confidence_bytes)}` },
        { key: t("待复核目录", "Review residual"), value: `${reviewCount} · ${formatBytes(orp.review_bytes)}` }
      );
      let wsIdx = 0;
      for (const c of orp.candidates.slice(0, 16 - items.length)) {
        const itemId = id++;
        let safeLabel = c.app_or_project_name;
        if (c.kind === "ide_workspace") {
          wsIdx += 1;
          const ideOnly = c.app_or_project_name.split(" · ")[0] || "IDE";
          safeLabel = props.locale === "zh" ? `${ideOnly} 失效工作区 #${wsIdx}` : `${ideOnly} workspace #${wsIdx}`;
        }
        items.push({
          id: itemId,
          label: safeLabel,
          category: c.kind,
          size_mib: toMiB(c.size_bytes),
          count: c.file_count,
          age_days: c.inactive_days,
          risk_tag: c.confidence === "high" ? "high_confidence" : "needs_review",
        });
        localMeta[itemId] = {
          title: c.app_or_project_name,
          subtitle: c.path,
          localPath: c.path,
          metricText: formatBytes(c.size_bytes),
        };
      }
    }

    const fp = `${im?.apps.length ?? -1}:${im?.total_attachment_bytes ?? 0}:${orp?.candidates.length ?? -1}:${orp?.high_confidence_bytes ?? 0}:${orp?.review_bytes ?? 0}:${props.locale}`;
    aiSpecialistsState.value = { fingerprint: fp, summaryMetrics, items, localMeta };
  },
  { immediate: true }
);
</script>

<template>
  <div class="cd-content-stack gap-4">
    <!-- 1. IM / Office Storage Audit -->
    <section class="cd-content-stack sp-card">
      <div class="cd-control-row justify-between flex-wrap gap-2">
        <div class="min-w-0">
          <h2 class="sp-card-title">
            <Icon name="shield" :size="15" />
            {{ t("通讯存储审计", "Messaging storage") }}
          </h2>
          <p class="sp-card-sub">
            {{
              t(
                "只读审计通讯应用占用，聊天库 L0 保护，可直接清理运行缓存或迁移目录。",
                "Audits messaging storage read-only; chat databases stay protected while caches can be cleaned."
              )
            }}
          </p>
        </div>
        <div class="cd-control-row shrink-0">
          <button
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="loadingIm"
            @click="scanImStorage"
          >
            <Icon name="search" :size="13" />
            {{ loadingIm ? t("扫描中…", "Scanning…") : imAudit ? t("重新扫描", "Rescan") : t("扫描存储", "Scan") }}
          </button>
        </div>
      </div>

      <div v-if="loadingIm" class="cd-work-strip" role="status">
        <div class="flex items-center gap-2 text-xs">
          <span class="cd-spinner" aria-hidden="true" />
          <span>{{ t("只读统计存储占用中…", "Calculating storage read-only…") }}</span>
        </div>
      </div>
      <p v-if="imError" class="cd-inline-note cd-error text-xs" role="alert">{{ imError }}</p>

      <template v-if="imAudit">
        <div class="cd-control-row justify-between flex-wrap gap-3 py-1">
          <div class="cleanup-totals flex-wrap gap-4">
            <div>
              <span>{{ t("聊天库（L0 保护）", "Chat DB (L0)") }}</span>
              <strong>{{ formatBytes(imAudit.total_protected_db_bytes) }}</strong>
            </div>
            <div>
              <span>{{ t("接收附件", "Attachments") }}</span>
              <strong>{{ formatBytes(imAudit.total_attachment_bytes) }}</strong>
            </div>
            <div>
              <span>{{ t("运行缓存", "Cache") }}</span>
              <strong>{{ formatBytes(imAudit.total_pure_cache_bytes) }}</strong>
            </div>
          </div>
          <button
            v-if="imAudit.total_pure_cache_bytes > 0"
            type="button"
            class="cd-button cd-button-outline cd-button-sm shrink-0"
            @click="requestCleanAllImCaches"
          >
            <Icon name="broom" :size="13" />
            {{ t("清理全部运行缓存", "Clean all caches") }}
          </button>
        </div>
        <div v-if="!imAudit.apps.length" class="cd-empty text-xs">
          {{ t("未检测到受支持的本地即时通讯数据目录。", "No supported local IM data roots detected.") }}
        </div>
        <table v-else class="cd-data-table cd-data-table-compact">
          <thead>
            <tr>
              <th>{{ t("应用 / 路径", "App / Path") }}</th>
              <th class="cd-number">{{ t("聊天库 (L0)", "DB (L0)") }}</th>
              <th class="cd-number">{{ t("附件", "Attachments") }}</th>
              <th class="cd-number">{{ t("缓存", "Cache") }}</th>
              <th class="cd-number">{{ t("操作", "Action") }}</th>
            </tr>
          </thead>
          <tbody>
            <template
              v-for="app in imAudit.apps"
              :key="imAppRowKey(app)"
            >
              <tr
                :class="{ 'is-row-expanded': expandedImAppKey === imAppRowKey(app) }"
                @contextmenu="openPathMenu($event, app.root_path)"
              >
                <td class="min-w-0">
                  <div class="font-medium flex items-center gap-1.5 flex-wrap">
                    <span>{{ locale === "zh" ? app.app_name_zh : app.app_name_en }}</span>
                    <span
                      v-if="app.is_on_system_drive"
                      class="sp-tag"
                      :title="t('建议迁至非系统盘', 'Move off system drive')"
                    >
                      {{ t("系统盘", "System drive") }}
                    </span>
                  </div>
                  <div class="cd-path cd-code truncate text-[11px]" :title="app.root_path">{{ app.root_path }}</div>
                </td>
                <td class="cd-number whitespace-nowrap cd-muted">
                  {{ formatBytes(app.chat_db_protected_bytes) }}
                </td>
                <td class="cd-number whitespace-nowrap font-medium">
                  {{ formatBytes(app.attachment_bytes) }}
                </td>
                <td class="cd-number whitespace-nowrap">
                  {{ formatBytes(app.pure_cache_bytes) }}
                </td>
                <td class="cd-number whitespace-nowrap">
                  <div class="inline-flex items-center gap-1">
                    <button
                      v-if="app.pure_cache_bytes > 0 && app.pure_cache_dirs.length"
                      type="button"
                      class="cd-button cd-button-outline cd-button-xs"
                      :aria-expanded="app.pure_cache_dirs.length <= 3 ? expandedImAppKey === imAppRowKey(app) : undefined"
                      @click="requestCleanImAppCache(app)"
                    >
                      {{ t("清缓存", "Clean cache") }}
                    </button>
                    <button
                      v-if="app.is_on_system_drive"
                      type="button"
                      class="cd-button cd-button-quiet cd-button-xs"
                      @click="emit('relocate-path', app.root_path)"
                    >
                      {{ t("迁移", "Migrate") }}
                    </button>
                    <span
                      v-if="!(app.pure_cache_bytes > 0 && app.pure_cache_dirs.length) && !app.is_on_system_drive"
                      class="cd-muted text-[11px]"
                    >
                      —
                    </span>
                  </div>
                </td>
              </tr>
              <tr
                v-if="expandedImAppKey === imAppRowKey(app)"
                class="disk-inline-expand-row"
              >
                <td colspan="5">
                  <InlineCleanPanel
                    :candidates="buildImAppCandidates(app)"
                    :volumes="volumes"
                    :locale="locale"
                    :default-track="defaultTrack"
                    :default-cooling-hours="defaultCoolingHours"
                    @close="closeInlineIm(true)"
                    @executed="onInlineImExecuted"
                    @restored="onInlineImExecuted"
                    @open-recovery="closeInlineIm(false); emit('open-recovery', $event)"
                  />
                </td>
              </tr>
            </template>
          </tbody>
        </table>
      </template>
    </section>

    <!-- 2. Virtual Disk Compaction & Containers (single unified place, zero drawer duplication) -->
    <section class="cd-content-stack sp-card">
      <VhdxCompactPanel
        :locale="locale"
        :refresh-after-run="() => { emit('refresh-overview'); void loadDockerUsage(); }"
      />
      <div v-if="dockerUsage?.length" class="sp-docker-strip">
        <div v-for="row in dockerUsage" :key="row.category" class="sp-docker-cell">
          <span class="cd-muted text-[11px]">Docker · {{ dockerCategoryLabel(row.category) }}</span>
          <strong class="cd-number text-xs">{{ row.size }}</strong>
          <small class="cd-muted text-[11px]">{{ t(`${row.count} 项 · ${row.active} 活跃`, `${row.count} · ${row.active} active`) }}</small>
        </div>
      </div>
    </section>

    <!-- 3. Orphaned Software Leftovers Detector -->
    <section class="cd-content-stack sp-card">
      <div class="cd-control-row justify-between flex-wrap gap-2">
        <div class="min-w-0">
          <h2 class="sp-card-title">
            <Icon name="archive" :size="15" />
            {{ t("软件残留清理", "Residual files") }}
          </h2>
          <p class="sp-card-sub">
            {{
              t(
                "扫描已卸载及旧版软件残留目录，清理前自动移入隔离区。",
                "Scans residual folders left by removed or legacy apps. Quarantined before removal."
              )
            }}
          </p>
        </div>
        <button
          type="button"
          class="cd-button cd-button-primary cd-button-sm shrink-0"
          :disabled="loadingOrphans || quarantining"
          @click="scanOrphans"
        >
          <Icon name="search" :size="13" />
          {{ loadingOrphans ? t("扫描中…", "Scanning…") : orphanReport ? t("重新扫描", "Rescan") : t("开始扫描", "Scan") }}
        </button>
      </div>

      <div v-if="loadingOrphans" class="cd-work-strip" role="status">
        <div class="flex items-center gap-2 text-xs">
          <span class="cd-spinner" aria-hidden="true" />
          <span>{{ t("正在核对已安装软件索引与残留目录…", "Indexing installed software and auditing residual directories…") }}</span>
        </div>
      </div>

      <p v-if="orphanError" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ orphanError }}</p>

      <div v-if="quarantineResult" class="cd-result-banner" role="status" data-kind="ok">
        <span class="cd-result-icon"><Icon name="check" :size="15" /></span>
        <span class="min-w-0 flex-1 text-xs">
          <strong>
            {{
              t(
                `已移入隔离区 ${quarantineResult.moved_items} 项（${formatBytes(quarantineResult.moved_bytes)}）`,
                `Quarantined ${quarantineResult.moved_items} item(s) (${formatBytes(quarantineResult.moved_bytes)})`
              )
            }}
          </strong>
          <span v-if="quarantineResult.skipped_items" class="block cd-muted mt-0.5">
            {{ t(`跳过 ${quarantineResult.skipped_items} 项`, `Skipped ${quarantineResult.skipped_items} item(s)`) }}
          </span>
          <ul
            v-if="quarantineResult.skipped_reasons?.length"
            class="mt-1 space-y-0.5 text-[11px] cd-muted break-all"
          >
            <li v-for="(reason, idx) in quarantineResult.skipped_reasons.slice(0, 6)" :key="idx">
              {{ reason }}
            </li>
          </ul>
          <span v-if="rollbackNotice" class="block mt-0.5">{{ rollbackNotice }}</span>
        </span>
        <button
          v-if="quarantineResult.moved_items > 0 && !rollbackNotice"
          type="button"
          class="cd-button cd-button-outline cd-button-sm"
          :disabled="rollingBack"
          @click="restoreLastOrphanSession"
        >
          {{ rollingBack ? t("还原中…", "Restoring…") : t("还原", "Restore") }}
        </button>
      </div>

      <template v-if="orphanReport">
        <div class="cd-control-row justify-between flex-wrap gap-2">
          <div class="cd-control-row text-xs">
            <button
              type="button"
              class="cd-button cd-button-xs"
              :class="confidenceFilter === 'all' ? 'cd-button-outline' : 'cd-button-quiet'"
              @click="confidenceFilter = 'all'"
            >
              {{ t("全部", "All") }} ({{ orphanReport.candidates.length }})
            </button>
            <button
              type="button"
              class="cd-button cd-button-xs"
              :class="confidenceFilter === 'high' ? 'cd-button-outline' : 'cd-button-quiet'"
              @click="confidenceFilter = 'high'"
            >
              {{ t("高置信", "High") }} · {{ formatBytes(orphanReport.high_confidence_bytes) }}
            </button>
            <button
              type="button"
              class="cd-button cd-button-xs"
              :class="confidenceFilter === 'review' ? 'cd-button-outline' : 'cd-button-quiet'"
              @click="confidenceFilter = 'review'"
            >
              {{ t("待复核", "Review") }} · {{ formatBytes(orphanReport.review_bytes) }}
            </button>
          </div>
          <div class="cd-control-row">
            <button
              v-if="orphanReport.candidates.some((c) => c.confidence === 'high')"
              type="button"
              class="cd-button cd-button-quiet cd-button-xs"
              :disabled="quarantining"
              @click="selectAllHighConfidence"
            >
              {{ t("全选高置信", "Select high") }}
            </button>
            <button
              v-if="visibleOrphans.length"
              type="button"
              class="cd-button cd-button-quiet cd-button-xs"
              :disabled="quarantining"
              @click="selectAllVisibleOrphans"
            >
              {{ t("全选当前", "Select shown") }}
            </button>
            <button
              v-if="selectedOrphans.length"
              type="button"
              class="cd-button cd-button-quiet cd-button-xs"
              :disabled="quarantining"
              @click="selectedOrphanPaths = new Set()"
            >
              {{ t("清空", "Clear") }}
            </button>
          </div>
        </div>

        <div v-if="!visibleOrphans.length" class="cd-empty text-xs">
          {{ t("当前条件下未发现软件残留目录。", "No residual directories match this filter.") }}
        </div>
        <div v-else class="cleanup-list">
          <label
            v-for="item in visibleOrphans"
            :key="item.id"
            class="cleanup-item cleanup-row cursor-pointer py-2.5 px-3"
            @contextmenu="openPathMenu($event, item.path)"
          >
            <input
              type="checkbox"
              :checked="selectedOrphanPaths.has(item.path)"
              :disabled="quarantining"
              @change="toggleOrphan(item.path)"
            />
            <span class="min-w-0 flex-1">
              <strong class="flex items-center gap-1.5 flex-wrap text-xs" style="color: var(--cd-ink)">
                <span class="truncate">{{ item.app_or_project_name }}</span>
                <span
                  class="cd-risk-tag"
                  :data-risk="item.confidence === 'high' ? 'L4' : 'L3'"
                >
                  <span class="cd-risk-dot" :data-risk="item.confidence === 'high' ? 'L4' : 'L3'" aria-hidden="true" />
                  <span>{{ item.confidence === "high" ? t("高置信", "High") : t("待复核", "Review") }}</span>
                </span>
                <span class="font-normal text-[11px] cd-muted">
                  {{ kindLabel(item) }} · {{ item.inactive_days }}{{ t(" 天未修改", "d inactive") }}
                </span>
              </strong>
              <small class="block truncate text-[11px] cd-muted" :title="locale === 'zh' ? item.reason_zh : item.reason_en">
                {{ locale === "zh" ? item.reason_zh : item.reason_en }}
              </small>
              <small class="block truncate text-[11px] cd-code cd-path" :title="item.path">
                {{ item.path }}
              </small>
            </span>
            <strong class="cd-number text-xs whitespace-nowrap shrink-0">
              {{ formatBytes(item.size_bytes) }}
            </strong>
          </label>
        </div>

        <div v-if="visibleOrphans.length || selectedOrphans.length" class="cd-action-bar mt-2">
          <span v-if="selectedOrphans.length">
            {{ t("已选", "Selected") }} {{ selectedOrphans.length }} {{ t("项", "items") }} ·
            <strong class="cd-number">{{ formatBytes(selectedOrphanBytes) }}</strong>
            <small class="sp-tag ml-2">{{ t("≥72h 可还原", "≥72h rollback") }}</small>
          </span>
          <span v-else class="cd-muted text-xs">
            {{ t("勾选项目后移入隔离区（保留 72 小时可还原）", "Select items to quarantine (72h rollback)") }}
          </span>
          <button
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="!selectedOrphans.length || quarantining"
            @click="isolateSelectedOrphans"
          >
            <span v-if="quarantining" class="cd-spinner cd-spinner-invert" aria-hidden="true" />
            {{ checkingOrphans ? t("核对中…", "Checking…") : quarantining ? t("隔离中…", "Isolating…") : t("移入隔离区", "Quarantine") }}
          </button>
        </div>
      </template>
    </section>
  </div>
</template>
