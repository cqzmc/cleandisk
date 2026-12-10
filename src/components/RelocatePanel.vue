<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { normalizePath, relocationCandidates } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
import {
  aiMigrationState,
  genericFolderRole,
  toMiB,
  type AiContextItem,
  type AiLocalItemMeta,
} from "../aiContext";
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
const dstPath = ref("");
const destinationDrive = ref("");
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

const suggestions = computed(() => relocationCandidates(props.snapshot));
const possibleDestinations = computed(() => props.volumes.filter((volume) =>
  volume.drive_type === "Fixed" && volume.filesystem.toUpperCase() === "NTFS"
  && normalizePath(volume.root) !== normalizePath(srcPath.value).slice(0, 2)));
watch([srcPath, dstPath], () => { validation.value = null; });
watch([srcPath, destinationDrive], () => {
  if (!possibleDestinations.value.some((volume) => volume.root === destinationDrive.value)) {
    destinationDrive.value = possibleDestinations.value[0]?.root ?? "";
  }
  const name = srcPath.value.trim().replace(/[\\/]+$/, "").split(/[\\/]/).at(-1);
  dstPath.value = destinationDrive.value && name && !name.endsWith(":")
    ? destinationDrive.value.replace(/[\\/]+$/, "") + "\\CleanDiskData\\" + name : "";
}, { immediate: true });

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
      return { id: "cleanup", label: t("删除备份…", "Remove backup…") };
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
    dstPath.value = "";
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
  if (stage === "link" && !window.confirm(t("请先完全退出使用此目录的软件。切换后，原盘会保留一份备份。现在切换？",
    "Close any apps using this folder. A backup stays on the source drive after switching. Switch now?"))) return;
  if (stage === "cleanup" && !window.confirm(t("请确认软件已能从新位置正常读取和写入。删除原盘备份后，无法通过此任务还原。继续删除？",
    "Confirm the app can read and write at the new location. Removing the original backup ends rollback for this job. Continue?"))) return;
  if (stage === "rollback" && !window.confirm(t("还原将重新启用原盘备份。切换后写入的文件会留在目标盘。现在还原？",
    "Restore the original backup? Files written after switching stay on the destination drive."))) return;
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
      <form class="cd-content-stack relocation-form" @submit.prevent="runValidate">
        <label>{{ t("原目录", "Source folder") }}
          <input v-model.trim="srcPath" class="cd-field cd-code" :disabled="!!busy" :placeholder="snapshot?.root_path ?? 'C:\\'" />
        </label>
        <label>{{ t("目标盘", "Destination drive") }}
          <select v-model="destinationDrive" class="cd-field" :disabled="!srcPath || !!busy || !possibleDestinations.length">
            <option value="" disabled>{{ t("选择目标盘", "Choose a drive") }}</option>
            <option v-for="volume in possibleDestinations" :key="volume.root" :value="volume.root">
              {{ volume.root }} · {{ formatBytes(volume.free_bytes) }} {{ t("可用", "free") }}
            </option>
          </select>
        </label>
        <p v-if="!possibleDestinations.length" class="cd-muted">{{ t("需要另一块固定 NTFS 磁盘。", "A second fixed NTFS drive is required.") }}</p>
        <p v-else-if="dstPath" class="cd-path break-all">{{ t("新位置", "Destination") }} · {{ dstPath }}</p>
        <details v-if="possibleDestinations.length">
          <summary class="cd-button cd-button-quiet cd-button-sm">{{ t("自定义目标目录", "Customize destination folder") }}</summary>
          <label class="sr-only" for="relocation-destination">{{ t("新位置", "Destination") }}</label>
          <input id="relocation-destination" v-model.trim="dstPath" class="cd-field cd-code" :disabled="!!busy" />
        </details>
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
        <h2>{{ t("推荐迁移目录", "Suggested folders") }}</h2>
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
        <label v-if="jobs.length" class="cd-inline-field ml-auto"><input v-model="showFinished" type="checkbox" />{{ t("显示已完成", "Show finished") }}</label>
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
