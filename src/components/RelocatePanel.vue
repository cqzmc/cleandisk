<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { containsPath, normalizePath, relocationCandidates } from "../scanInsights";
import { openPathMenu, requestConfirm } from "../uiFeedback";
import {
  aiMigrationState,
  genericFolderRole,
  toMiB,
  type AiContextItem,
  type AiLocalItemMeta,
} from "../aiContext";
import FolderTreePicker from "./FolderTreePicker.vue";
import type { DirNode, RelocationJob, RelocationStepReport, RelocationValidation, ScanSnapshot, VolumeInfo } from "../types";

const props = defineProps<{ locale: "zh" | "en"; snapshot: ScanSnapshot | null; volumes: VolumeInfo[]; source: string }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const srcPath = ref(props.source);
watch(
  () => props.source,
  (next) => {
    if (next && !busy.value) {
      srcPath.value = next;
    }
  }
);
const destinationParent = ref("");
const destinationFolderName = ref("");
const validation = ref<RelocationValidation | null>(null);
const jobs = ref<RelocationJob[]>([]);
const lastStep = ref<RelocationStepReport | null>(null);
const busy = ref("");
const errMsg = ref("");
const linkRetry = ref("");
const showFinished = ref(false);
const elapsedMs = ref(0);
let tickTimer: number | null = null;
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
onUnmounted(stopClock);
const visibleJobs = computed(() => showFinished.value ? jobs.value
  : jobs.value.filter((job) => job.stage !== "cleaned" && job.stage !== "rolled_back"));

const rawSuggestions = computed(() => relocationCandidates(props.snapshot));
const liveStats = ref<Record<string, { exists: boolean; ondisk_bytes: number; file_count: number }>>({});
const verifyingSizes = ref(false);
const sizesVerified = ref(false);
let verifyRevision = 0;

const MIN_RELOCATE_BYTES = 256 * 1024 * 1024;

const suggestions = computed<DirNode[]>(() => {
  const base = rawSuggestions.value;
  if (!Object.keys(liveStats.value).length) return base;
  const updated: DirNode[] = [];
  for (const node of base) {
    const stat = liveStats.value[node.path];
    if (!stat) {
      updated.push(node);
      continue;
    }
    if (!stat.exists || stat.ondisk_bytes < MIN_RELOCATE_BYTES) continue;
    updated.push({
      ...node,
      ondisk_bytes: stat.ondisk_bytes,
      file_count: stat.file_count,
    });
  }
  updated.sort((a, b) => b.ondisk_bytes - a.ondisk_bytes);
  return updated;
});

const snapshotAgeInfo = computed(() => {
  const iso = props.snapshot?.scanned_at;
  if (!iso) return { text: "", stale: false };
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return { text: "", stale: false };
  const ageHours = (Date.now() - date.getTime()) / 3600000;
  const pad = (n: number) => String(n).padStart(2, "0");
  const stamp = `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
  return {
    text: stamp,
    stale: ageHours >= 24,
  };
});

async function verifySuggestionSizes() {
  const list = rawSuggestions.value;
  const rev = ++verifyRevision;
  if (!list.length) {
    liveStats.value = {};
    sizesVerified.value = false;
    verifyingSizes.value = false;
    return;
  }
  verifyingSizes.value = true;
  try {
    const stats = await invoke<
      Array<{ path: string; exists: boolean; ondisk_bytes: number; file_count: number }>
    >("verify_observed_folders", {
      paths: list.map((node) => node.path),
    });
    if (rev !== verifyRevision) return;
    const next: Record<string, { exists: boolean; ondisk_bytes: number; file_count: number }> = {};
    for (const item of stats) {
      next[item.path] = {
        exists: item.exists,
        ondisk_bytes: item.ondisk_bytes,
        file_count: item.file_count,
      };
    }
    liveStats.value = next;
    sizesVerified.value = true;
  } catch {
    // Keep snapshot estimates if live verification is unavailable.
  } finally {
    if (rev === verifyRevision) {
      verifyingSizes.value = false;
    }
  }
}

watch(
  () => `${props.snapshot?.id ?? ""}|${rawSuggestions.value.map((n) => n.path).join("\n")}`,
  () => {
    liveStats.value = {};
    sizesVerified.value = false;
    void verifySuggestionSizes();
  },
  { immediate: true }
);
const possibleDestinations = computed(() => props.volumes.filter((volume) =>
  volume.drive_type === "Fixed" && volume.filesystem.toUpperCase() === "NTFS"
  && normalizePath(volume.root) !== normalizePath(srcPath.value).slice(0, 2)));

function leafNameOf(path: string): string {
  const cleaned = path.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const leaf = cleaned.split(/[\\/]/).at(-1) ?? "";
  return leaf.endsWith(":") ? "" : leaf;
}

function joinDestinationPath(parent: string, leaf: string): string {
  const cleanParent = parent.trim().replace(/[\\/]+$/, "");
  const cleanLeaf = leaf.trim().replace(/^[\\/]+|[\\/]+$/g, "");
  if (!cleanParent || !cleanLeaf) return "";
  return `${cleanParent}\\${cleanLeaf}`;
}

const dstPath = computed(() => joinDestinationPath(destinationParent.value, destinationFolderName.value));

watch(srcPath, (next) => {
  destinationFolderName.value = leafNameOf(next);
}, { immediate: true });

watch(
  [srcPath, possibleDestinations],
  () => {
    const valid =
      destinationParent.value.trim().length > 0 &&
      possibleDestinations.value.some((vol) => containsPath(vol.root, destinationParent.value));
    if (!valid) {
      const firstRoot = possibleDestinations.value[0]?.root ?? "";
      destinationParent.value = firstRoot
        ? `${firstRoot.replace(/[\\/]+$/, "")}\\CleanDiskData`
        : "";
    }
  },
  { immediate: true }
);

watch([srcPath, dstPath], () => { validation.value = null; });

function chooseSource(node: DirNode) {
  srcPath.value = node.path;
}

function stageLabel(stage: RelocationJob["stage"]): string {
  const map: Record<RelocationJob["stage"], [string, string]> = {
    init: ["待开始", "Ready"],
    copied: ["已复制", "Copied"],
    checked: ["已校验", "Verified"],
    synced: ["待切换", "Ready to switch"],
    linked: ["已切换，备份保留", "Switched, backup retained"],
    cleaning: ["清理中", "Cleaning"],
    rolled_back: ["已还原", "Restored"],
    cleaned: ["已完成", "Done"],
  };
  const [zh, en] = map[stage] ?? [stage, stage];
  return t(zh, en);
}

function nextStep(job: RelocationJob): { id: string; label: string } | null {
  switch (job.stage) {
    case "init":
    case "copied":
    case "checked":
      return { id: "prepare", label: t("继续复制", "Resume copy") };
    case "synced":
      if (linkRetry.value === job.job_id) return { id: "sync", label: t("重新同步", "Resync") };
      return { id: "link", label: t("切换位置", "Switch") };
    case "linked":
    case "cleaning":
      return { id: "cleanup", label: t("删除备份", "Remove backup") };
    default:
      return null;
  }
}

async function refreshJobs() {
  try {
    jobs.value = await invoke<RelocationJob[]>("list_relocation_jobs");
  } catch (e) {
    errMsg.value = String(e);
  }
}

async function runValidate() {
  if (!srcPath.value.trim() || !dstPath.value.trim() || busy.value) return;
  busy.value = "validate";
  errMsg.value = "";
  try {
    validation.value = await invoke<RelocationValidation>("validate_relocation", {
      srcPath: srcPath.value.trim(),
      dstPath: dstPath.value.trim(),
    });
  } catch (e) {
    errMsg.value = String(e);
  } finally {
    busy.value = "";
  }
}

async function createJob() {
  if (!validation.value?.allowed || busy.value) return;
  busy.value = "create";
  errMsg.value = "";
  try {
    const job = await invoke<RelocationJob>("create_relocation_job", {
      srcPath: srcPath.value.trim(),
      dstPath: dstPath.value.trim(),
    });
    validation.value = null;
    srcPath.value = "";
    destinationFolderName.value = "";
    jobs.value = [job, ...jobs.value];
    busy.value = "";
    await execStage(job, "prepare");
  } catch (e) {
    errMsg.value = String(e);
  } finally {
    busy.value = "";
  }
}

async function execStage(job: RelocationJob, stage: string) {
  if (busy.value) return;
  if (stage === "link") {
    const ok = await requestConfirm({
      title: t("切换目录联接", "Switch Folder Junction"),
      message: t(
        "请先退出正在使用此目录的软件。切换后原盘保留完整备份，本盘立即增加 0 B。请先验证应用能打开、保存。",
        "Close all apps using this folder first. A full backup remains on the source drive after switching."
      ),
      detail: `${job.src_path} → ${job.dst_path}`,
      confirmText: t("立即切换", "Switch now"),
      cancelText: t("取消", "Cancel"),
      tone: "warn",
      icon: "link",
    });
    if (!ok) return;
  }
  if (stage === "cleanup") {
    const ok = await requestConfirm({
      title: t("删除原盘备份", "Remove Original Backup"),
      message: t(
        "请确认相关软件已能从新位置正常读取和写入数据。",
        "Verify the app reads and writes cleanly at the new location before removing the backup."
      ),
      detail: job.src_path,
      warning: t(
        "删除原盘备份后，将无法再通过此迁移任务回滚还原。",
        "Once removed, this migration job can no longer be rolled back."
      ),
      confirmText: t("确认删除", "Delete backup"),
      cancelText: t("取消", "Cancel"),
      tone: "danger",
      icon: "trash",
    });
    if (!ok) return;
  }
  if (stage === "rollback") {
    const ok = await requestConfirm({
      title: t("还原原盘备份", "Restore Original Backup"),
      message: t(
        "还原将重新启用原盘备份并移除目录联接。",
        "Restoring re-enables the original backup and removes the junction."
      ),
      detail: job.src_path,
      warning: t(
        "切换联接后新写入的数据仍保留在目标盘，不会被删除。",
        "Files written after switching stay on the destination drive."
      ),
      confirmText: t("确认还原", "Restore now"),
      cancelText: t("取消", "Cancel"),
      tone: "warn",
      icon: "history",
    });
    if (!ok) return;
  }
  busy.value = `${job.job_id}:${stage}`;
  errMsg.value = "";
  lastStep.value = null;
  startClock();
  try {
    const steps = stage === "prepare"
      ? ({ init: ["copy", "check", "sync"], copied: ["check", "sync"], checked: ["sync"] } as Record<string, string[]>)[job.stage] ?? []
      : [stage];
    for (const step of steps) {
      const result = await invoke<RelocationStepReport>("run_relocation_stage", { jobId: job.job_id, stage: step });
      lastStep.value = result;
      jobs.value = jobs.value.map((item) => item.job_id === job.job_id ? result.job : item);
      if (result.blocked) break;
      if (step === "sync" && linkRetry.value === job.job_id) linkRetry.value = "";
    }
  } catch (e) {
    errMsg.value = String(e);
    if (stage === "link" && errMsg.value.includes("changed since")) linkRetry.value = job.job_id;
  } finally {
    await refreshJobs();
    busy.value = "";
    stopClock();
  }
}

onMounted(refreshJobs);

watch(
  [suggestions, jobs, validation, possibleDestinations, () => props.locale],
  () => {
    const cands = suggestions.value;
    const activeJobs = jobs.value.filter(
      (j) => j.stage !== "cleaned" && j.stage !== "rolled_back"
    );
    if (!cands.length && !activeJobs.length && !validation.value) {
      aiMigrationState.value = null;
      return;
    }
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    let id = 1;
    cands.slice(0, 10).forEach((node, idx) => {
      const itemId = id++;
      const role = genericFolderRole(node.name, props.locale);
      items.push({
        id: itemId,
        label: `${role} #${idx + 1}`,
        category: "migration_candidate",
        size_mib: toMiB(node.ondisk_bytes),
        count: node.file_count,
        detail: node.is_reparse_point ? "reparse_point" : "directory",
      });
      localMeta[itemId] = {
        title: node.name,
        subtitle: node.path,
        localPath: node.path,
        metricText: formatBytes(node.ondisk_bytes),
      };
    });
    activeJobs.slice(0, 6).forEach((job, idx) => {
      const itemId = id++;
      items.push({
        id: itemId,
        label: props.locale === "zh" ? `迁移任务 #${idx + 1}` : `Migration task #${idx + 1}`,
        category: "migration_job",
        size_mib: toMiB(job.total_bytes),
        risk_tag: job.stage,
        detail: stageLabel(job.stage),
      });
      localMeta[itemId] = {
        title: `${stageLabel(job.stage)} · ${job.src_path.split("\\").at(-1) || job.src_path}`,
        subtitle: job.src_path,
        localPath: job.src_path,
        metricText: formatBytes(job.total_bytes),
      };
    });
    const totalCandBytes = cands.reduce((s, n) => s + n.ondisk_bytes, 0);
    const maxTargetFree = possibleDestinations.value.reduce((m, v) => Math.max(m, v.free_bytes), 0);
    aiMigrationState.value = {
      fingerprint: `${cands.length}:${totalCandBytes}:${activeJobs.map((j) => j.stage).join(",")}:${validation.value?.allowed ?? "none"}:${maxTargetFree}:${props.locale}`,
      summaryMetrics: [
        { key: t("候选目录", "Candidates"), value: `${cands.length} · ${formatBytes(totalCandBytes)}` },
        { key: t("进行中任务", "Active tasks"), value: String(activeJobs.length) },
        {
          key: t("可用 NTFS 盘", "NTFS targets"),
          value: possibleDestinations.value.length
            ? `${possibleDestinations.value.length} (${t("最大可用", "max free")} ${formatBytes(maxTargetFree)})`
            : "0",
        },
      ],
      items,
      localMeta,
    };
  },
  { immediate: true }
);
</script>

<template>
  <div class="cd-content-stack">
    <div class="relocation-layout">
      <form class="cd-content-stack relocation-form" @submit="$event.preventDefault(); runValidate()">
        <div class="relocation-field">
          <span class="relocation-field-label">{{ t("原目录", "Source folder") }}</span>
          <FolderTreePicker
            v-model="srcPath"
            :drive="snapshot?.root_path ?? 'C:\\'"
            :volumes="volumes"
            :locale="locale"
            :disabled="!!busy"
            :placeholder="snapshot?.root_path ?? 'C:\\'"
            :aria-label="t('原目录', 'Source folder')"
            hide-this-pc-root
          />
        </div>
        <div class="relocation-field">
          <span class="relocation-field-label">{{ t("目标目录", "Destination parent folder") }}</span>
          <FolderTreePicker
            v-model="destinationParent"
            :drive="possibleDestinations[0]?.root ?? ''"
            :volumes="possibleDestinations"
            :locale="locale"
            :disabled="!srcPath || !!busy || !possibleDestinations.length"
            :placeholder="possibleDestinations[0]?.root ? `${possibleDestinations[0].root}CleanDiskData` : t('选择目标盘或子文件夹', 'Choose drive or subfolder')"
            :aria-label="t('目标父目录', 'Destination parent folder')"
            hide-this-pc-root
            show-free-space
          />
          <small v-if="possibleDestinations.length" class="cd-muted text-[11px]">
            {{ t("展开目标盘选择子目录，或直接输入目标路径", "Expand a target drive for subfolders, or enter a custom path") }}
          </small>
        </div>
        <p v-if="!possibleDestinations.length" class="cd-muted">{{ t("需要另一块固定 NTFS 磁盘。", "A second fixed NTFS drive is required.") }}</p>
        <div v-else-if="srcPath" class="relocation-target-preview">
          <label class="relocation-leaf-row">
            <span class="cd-muted text-xs shrink-0">{{ t("子目录名", "Folder name") }}</span>
            <input
              v-model.trim="destinationFolderName"
              class="cd-field cd-field-compact cd-code flex-1 min-w-0"
              :disabled="!!busy"
              :placeholder="leafNameOf(srcPath)"
            />
          </label>
          <p v-if="dstPath" class="cd-path break-all">
            {{ t("新位置", "Destination") }} · <span class="cd-code">{{ dstPath }}</span>
          </p>
        </div>
        <div class="cd-control-row">
          <button v-if="!validation?.allowed" class="cd-button cd-button-primary" :disabled="!srcPath || !dstPath || !!busy">{{ busy === "validate" ? t("校验中…", "Checking…") : t("环境校验", "Validate") }}</button>
          <button v-else type="button" class="cd-button cd-button-primary" :disabled="!!busy"
            @click="createJob">{{ t("开始迁移", "Start migration") }}</button>
        </div>
        <div v-if="validation" class="relocation-feedback" :class="{ 'cd-error': !validation.allowed }" role="status">
          <strong>{{ validation.allowed ? t("校验通过，可执行迁移", "Validation passed") : t("安全校验未通过", "Validation blocked") }}</strong>
          <p v-for="item in validation.blockers" :key="item">{{ item }}</p>
          <p v-if="validation.allowed">{{ t("校验后可手动切换。", "Switch manually after verification.") }}</p>
        </div>
      </form>
      <section class="relocation-suggestions">
        <div class="flex items-center justify-between gap-2">
          <h2>{{ t("推荐迁移目录", "Suggested folders") }}</h2>
          <div v-if="rawSuggestions.length" class="flex items-center gap-1.5 text-[11px] cd-muted">
            <span v-if="verifyingSizes" class="inline-flex items-center gap-1">
              <span class="cd-spinner" aria-hidden="true" />
              {{ t("核验实时大小…", "Verifying…") }}
            </span>
            <span v-else-if="sizesVerified" style="color: var(--cd-accent)">
              {{ t("已实时核验", "Live") }}
            </span>
            <span
              v-else-if="snapshotAgeInfo.text"
              :style="snapshotAgeInfo.stale ? 'color: var(--cd-warn-ink)' : undefined"
              :title="t('来自磁盘扫描快照，点击刷新可核验当前真实占用', 'From disk snapshot; click refresh for live size')"
            >
              {{ t(`快照 ${snapshotAgeInfo.text}`, `Snap ${snapshotAgeInfo.text}`) }}
            </span>
            <button
              type="button"
              class="cd-button cd-button-quiet cd-button-xs"
              :disabled="verifyingSizes"
              :title="t('重新核验当前磁盘真实占用', 'Re-measure current on-disk size')"
              @click="verifySuggestionSizes"
            >
              {{ t("刷新", "Refresh") }}
            </button>
          </div>
        </div>
        <div v-if="!suggestions.length" class="cd-empty">
          {{ snapshot ? t("无合适候选目录", "No candidates on this drive") : t("扫描磁盘后显示候选", "Scan drive to list candidates") }}
        </div>
        <ul v-else>
          <li v-for="node in suggestions" :key="node.path">
            <button
              :aria-pressed="srcPath === node.path"
              :disabled="!!busy"
              :title="node.path"
              @click="chooseSource(node)"
              @contextmenu="openPathMenu($event, node.path)"
            >
              <span class="min-w-0"><strong class="block truncate">{{ node.name }}</strong><small class="cd-path truncate">{{ node.path }}</small></span>
              <span class="cd-number">{{ formatBytes(node.ondisk_bytes) }}</span>
            </button>
          </li>
        </ul>
      </section>
    </div>

    <div v-if="errMsg" class="cd-inline-note cd-error break-all" role="alert">{{ errMsg }}</div>
    <div v-if="lastStep" class="relocation-feedback" :class="{ 'cd-error': lastStep.blocked }" role="status">
      <p>{{ lastStep.message }}</p>
      <p v-if="lastStep.locking_processes.length">{{ t("占用程序", "Locking processes") }} · {{ lastStep.locking_processes.map((item) => item.app_name).join("、") }}</p>
    </div>

    <section class="relocation-jobs">
      <div class="cd-control-row relocation-job-heading">
        <h2>{{ t("迁移任务", "Migration tasks") }}</h2>
        <label v-if="jobs.length" class="cd-inline-field ml-auto"><input :checked="showFinished" type="checkbox" @change="showFinished = ($event.target as HTMLInputElement).checked" />{{ t("显示已完成", "Show finished") }}</label>
      </div>
      <div v-if="!visibleJobs.length" class="cd-empty">{{ t("暂无迁移任务", "No migration tasks") }}</div>
      <article v-for="job in visibleJobs" :key="job.job_id" class="relocation-job" :data-busy="busy.startsWith(job.job_id)">
        <div class="relocation-job-paths">
          <strong class="cd-path truncate" :title="job.src_path" @contextmenu="openPathMenu($event, job.src_path)">{{ job.src_path }}</strong>
          <span class="cd-path truncate" :title="job.dst_path" @contextmenu="openPathMenu($event, job.dst_path)">{{ t("至", "To") }} {{ job.dst_path }}</span>
          <span v-if="job.stage === 'linked'" class="cd-path truncate" :title="job.bak_path" @contextmenu="openPathMenu($event, job.bak_path)">{{ t("备份", "Backup") }} · {{ job.bak_path }}</span>
        </div>
        <span class="cd-muted cd-number">{{ stageLabel(job.stage) }} · {{ formatBytes(job.total_bytes) }}</span>
        <div class="cd-control-row relocation-job-actions">
          <button v-if="nextStep(job)" class="cd-button cd-button-outline cd-button-sm" :disabled="!!busy"
            @click="execStage(job, nextStep(job)!.id)">
            <span v-if="busy.startsWith(job.job_id) && !busy.endsWith(':rollback')" class="cd-spinner" aria-hidden="true" />
            {{ busy.startsWith(job.job_id) && !busy.endsWith(':rollback') ? `${t("执行中", "Working")} ${(elapsedMs / 1000).toFixed(1)}s` : nextStep(job)!.label }}
          </button>
          <button v-if="job.stage === 'linked'" class="cd-button cd-button-quiet cd-button-sm" :disabled="!!busy"
            @click="execStage(job, 'rollback')">{{ busy === `${job.job_id}:rollback` ? t("还原中…", "Restoring…") : t("还原", "Restore") }}</button>
        </div>
        <div v-if="busy.startsWith(job.job_id)" class="cd-progress-track cd-progress-track-thin w-full">
          <div class="cd-progress-fill cd-progress-indeterminate" />
        </div>
      </article>
    </section>
  </div>
</template>
