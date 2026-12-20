<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import {
  aiDeviceState,
  toMiB,
  type AiContextItem,
  type AiLocalItemMeta,
} from "../aiContext";
import Icon from "./Icon.vue";
import type { HardwareLiveMetrics, HardwareReport } from "../types";

const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const report = ref<HardwareReport | null>(null);
const live = ref<HardwareLiveMetrics | null>(null);
const loading = ref(true);
const copied = ref(false);
const errMsg = ref("");
let pollTimer: number | null = null;
let reportTimer: number | null = null;
let disposed = false;

const CHASSIS_ZH: Record<string, string> = {
  Desktop: "台式机", "Low Profile Desktop": "紧凑台式机", "Mini Tower": "迷你塔式",
  Tower: "塔式主机", Portable: "便携设备", Laptop: "笔记本", Notebook: "笔记本",
  "Sub Notebook": "轻薄本", "All-in-One": "一体机", Server: "服务器",
  Tablet: "平板电脑", Convertible: "变形本", Detachable: "二合一",
  "Mini PC": "迷你主机", "Hand Held": "掌机",
};
const POWER_ZH: Record<string, string> = {
  Balanced: "平衡", "High Performance": "高性能", "Power Saver": "节能", "Ultimate Performance": "卓越性能",
};

const fmtUnit = (n: number, div: number, small: string, big: string) => {
  if (n >= div) {
    const v = n / div;
    return `${Number.isInteger(v) ? v : v.toFixed(1)} ${big}`;
  }
  return `${n} ${small}`;
};

function formatUptime(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (props.locale === "zh") {
    return d > 0 ? `${d} 天 ${h} 小时 ${m} 分钟` : h > 0 ? `${h} 小时 ${m} 分钟` : `${Math.max(1, m)} 分钟`;
  }
  return d > 0 ? `${d}d ${h}h ${m}m` : h > 0 ? `${h}h ${m}m` : `${Math.max(1, m)}m`;
}

const formatCacheKb = (kb: number) => (kb ? fmtUnit(kb, 1024, "KB", "MB") : "");
const formatLinkSpeed = (mbps: number | null) => (mbps && mbps > 0 ? fmtUnit(mbps, 1000, "Mbps", "Gbps") : "—");
const localize = (raw: string, map: Record<string, string>, fallback = "") =>
  !raw ? fallback : props.locale === "zh" ? (map[raw] ?? raw) : raw;

function formatUnixDate(unix: number | null | undefined, withTime = false): string {
  if (!unix || unix <= 0) return "—";
  const d = new Date(unix * 1000);
  if (Number.isNaN(d.getTime())) return "—";
  return d.toLocaleString(
    props.locale === "zh" ? "zh-CN" : "en",
    withTime
      ? { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" }
      : { year: "numeric", month: "2-digit", day: "2-digit" }
  );
}

const hex4 = (n: number) => n.toString(16).toUpperCase().padStart(4, "0");
const pciId = (v: number, d: number) => (v || d ? `${hex4(v)}:${hex4(d)}` : "");
const displayScale = (pct: number, primary: boolean) =>
  pct > 0 ? `${pct}%` : primary && typeof window !== "undefined" && window.devicePixelRatio ? `${Math.round(window.devicePixelRatio * 100)}%` : "";
const formatSectorSize = (l: number, p: number) => (l <= 0 ? "" : p > 0 && p !== l ? `${l}/${p} B` : `${l} B`);
const metricTone = (pct: number) => (pct > 85 ? ["var(--cd-danger-ink)", "hw-val-danger"] : pct > 75 ? ["var(--cd-warn-ink)", "hw-val-warn"] : ["var(--cd-accent)", "hw-val-accent"]);
const tempToneClass = (temp: number, warn: number | null, crit: number | null) =>
  temp >= (crit ?? 70) ? "hw-val-danger" : temp >= (warn ?? 55) ? "hw-val-warn" : temp < 45 ? "hw-val-ok" : "";
const joinDots = (parts: Array<string | number | false | null | undefined>) => parts.filter(Boolean).join(" · ");

const currentCpuPct = computed(() => live.value?.cpu_usage_percent ?? 0);
const currentMemPct = computed(() => live.value?.memory_load_percent ?? report.value?.memory.load_percent ?? 0);
const currentMemUsed = computed(() => live.value?.memory_used_bytes ?? report.value?.memory.used_bytes ?? 0);
const currentMemTotal = computed(() => live.value?.memory_total_bytes ?? report.value?.memory.total_bytes ?? 0);
const currentMemAvail = computed(() => Math.max(0, currentMemTotal.value - currentMemUsed.value));
const currentCommitUsed = computed(
  () => live.value?.memory_used_commit_bytes ?? Math.max(0, (report.value?.memory.total_commit_bytes ?? 0) - (report.value?.memory.available_commit_bytes ?? 0))
);
const currentCommitTotal = computed(() => live.value?.memory_total_commit_bytes ?? report.value?.memory.total_commit_bytes ?? 0);
const currentUptime = computed(() => live.value?.uptime_seconds ?? report.value?.os.uptime_seconds ?? 0);
const currentBattery = computed(() => {
  const base = report.value?.battery;
  const cur = live.value?.battery;
  if (!base && !cur) return null;
  if (!base) return cur!;
  if (!cur) return base;
  return {
    ...base,
    present: cur.present,
    ac_connected: cur.ac_connected,
    charging: cur.charging,
    percent: cur.percent,
    life_remaining_seconds: cur.life_remaining_seconds,
    battery_saver: cur.battery_saver,
  };
});

const cpuBaseClock = computed(() => {
  const mhz = report.value?.cpu.base_mhz ?? 0;
  return mhz > 0 ? `${(mhz / 1000).toFixed(2)} GHz` : "";
});
const cpuMaxClock = computed(() => {
  const cpu = report.value?.cpu;
  return cpu && cpu.max_mhz > 0 && cpu.max_mhz !== cpu.base_mhz ? `${(cpu.max_mhz / 1000).toFixed(2)} GHz` : "";
});
const cpuFreqSummary = computed(() =>
  cpuBaseClock.value && cpuMaxClock.value
    ? `${cpuBaseClock.value} / ${t("最大", "Max")} ${cpuMaxClock.value}`
    : cpuBaseClock.value || cpuMaxClock.value || "—"
);
const cpuCacheSummary = computed(() => {
  const cpu = report.value?.cpu;
  if (!cpu) return "—";
  return joinDots([
    cpu.l1_cache_kb && `L1 ${formatCacheKb(cpu.l1_cache_kb)}`,
    cpu.l2_cache_kb && `L2 ${formatCacheKb(cpu.l2_cache_kb)}`,
    cpu.l3_cache_kb && `L3 ${formatCacheKb(cpu.l3_cache_kb)}`,
  ]) || "—";
});
const cpuCoresSummary = computed(() => {
  const cpu = report.value?.cpu;
  if (!cpu) return "—";
  const base = `${cpu.physical_cores} ${t("核", "C")} / ${cpu.logical_threads} ${t("线程", "T")}`;
  return cpu.performance_cores && cpu.efficiency_cores ? `${base} (${cpu.performance_cores}P + ${cpu.efficiency_cores}E)` : base;
});

const deviceTitle = computed(() => {
  const r = report.value;
  if (!r) return "";
  const { system_manufacturer: m, system_product: p } = r.board;
  if (m && p) return p.toLowerCase().startsWith(m.toLowerCase()) ? p : `${m} ${p}`;
  return p || m || r.os.computer_name || "Windows PC";
});
const activeDisplays = computed(() =>
  report.value?.displays?.length ? report.value.displays : report.value?.display ? [report.value.display] : []
);
const memTypeText = computed(() => [...new Set((report.value?.memory.modules ?? []).map((m) => m.memory_type).filter(Boolean))].join(" / "));
const memSpeedText = computed(() => {
  const speeds = (report.value?.memory.modules ?? []).map((m) => m.speed_mhz).filter((s) => s > 0);
  return speeds.length ? `${Math.max(...speeds)} MT/s` : "";
});
const memSpecSummary = computed(() => joinDots([memTypeText.value, memSpeedText.value]) || "—");

const boardRows = computed(() => {
  const b = report.value?.board;
  if (!b) return [];
  const rows: Array<[string, string, string?]> = [
    [t("制造商", "Manufacturer"), b.system_manufacturer || "—"],
    [t("主板型号", "Board model"), [b.board_manufacturer, b.board_product, b.board_version].filter(Boolean).join(" ") || "—", "cd-code"],
    [t("BIOS 厂商", "BIOS vendor"), b.bios_vendor || "—"],
    [t("BIOS 版本", "BIOS version"), `${b.bios_version || "—"}${b.bios_rom_size_mb > 0 ? ` (${b.bios_rom_size_mb} MB)` : ""}`, "cd-code"],
    [t("BIOS 日期", "BIOS date"), b.bios_date || "—", "cd-code"],
  ];
  if (b.system_serial) rows.push([t("序列号", "Serial"), b.system_serial, "cd-code"]);
  if (b.system_sku || b.system_family) rows.push([t("SKU / 系列", "SKU / Family"), joinDots([b.system_sku, b.system_family]), "cd-code"]);
  return rows;
});

const osRows = computed(() => {
  const o = report.value?.os;
  if (!o) return [];
  return [
    [t("系统名称", "Edition"), o.product_name],
    [t("计算机名", "Hostname"), o.computer_name || "—", "cd-code"],
    [t("当前用户", "User"), o.domain && o.domain !== o.computer_name ? `${o.domain}\\${o.username}` : o.username || "—", "cd-code"],
    [t("安装日期", "Installed"), formatUnixDate(o.install_date_unix), "cd-code"],
    [t("本次开机", "Boot time"), formatUnixDate(o.boot_time_unix, true), "cd-code"],
  ] as Array<[string, string, string?]>;
});

async function loadHardware() {
  loading.value = !report.value;
  errMsg.value = "";
  try {
    report.value = await invoke<HardwareReport>("get_hardware_report");
    live.value = await invoke<HardwareLiveMetrics>("get_hardware_live_metrics");
  } catch (e) {
    errMsg.value = String(e);
  } finally {
    loading.value = false;
  }
}

async function pollLive() {
  if (disposed) return;
  try { live.value = await invoke<HardwareLiveMetrics>("get_hardware_live_metrics"); } catch {}
  if (!disposed) pollTimer = window.setTimeout(pollLive, 2000);
}

async function pollHardware() {
  await loadHardware();
  if (!disposed) reportTimer = window.setTimeout(pollHardware, 60000);
}

async function copySpecs() {
  const r = report.value;
  if (!r) return;
  const b = r.board;
  const lines = [
    `[${t("设备概览", "Device Summary")}]`,
    `${t("设备型号", "Model")}: ${deviceTitle.value}${b.chassis_type ? ` (${localize(b.chassis_type, CHASSIS_ZH)})` : ""}`,
    b.system_serial ? `${t("设备序列号", "Serial")}: ${b.system_serial}` : "",
    `${t("主机名", "Hostname")}: ${r.os.computer_name || "—"}`,
    `${t("操作系统", "OS")}: ${r.os.product_name} ${r.os.display_version} (${r.os.build_number}) · ${r.os.architecture}`,
    `${t("运行时长", "Uptime")}: ${formatUptime(currentUptime.value)}`,
    "",
    `[${t("处理器", "Processor")}]`,
    `CPU: ${r.cpu.brand}`,
    `${t("核心 / 线程", "Cores / Threads")}: ${cpuCoresSummary.value}`,
    `${t("频率", "Clock")}: ${cpuFreqSummary.value}`,
    `${t("缓存", "Cache")}: ${cpuCacheSummary.value}`,
    r.cpu.socket ? `${t("插槽", "Socket")}: ${r.cpu.socket}` : "",
    r.cpu.identifier ? `${t("标识", "Identifier")}: ${r.cpu.identifier}` : "",
    "",
    `[${t("内存", "Memory")}]`,
    `${t("物理内存", "Physical RAM")}: ${formatBytes(r.memory.total_bytes)} (${r.memory.used_slots}/${r.memory.total_slots} ${t("插槽", "slots")})`,
    ...r.memory.modules.map((m, i) =>
      `DIMM ${i + 1}: ${Math.round(m.size_mb / 1024)} GB ${m.memory_type}${m.speed_mhz ? ` ${m.speed_mhz} MT/s` : ""}${m.form_factor ? ` ${m.form_factor}` : ""}${m.manufacturer ? ` · ${m.manufacturer}` : ""}${m.part_number ? ` · ${m.part_number}` : ""}`
    ),
    "",
    `[${t("显卡与显示", "Graphics & Display")}]`,
    ...r.gpus.map((g, i) =>
      `GPU ${i + 1}: ${g.name} [${pciId(g.vendor_id, g.device_id)}] · VRAM ${formatBytes(g.dedicated_vram_bytes)} · ${t("共享", "Shared")} ${formatBytes(g.shared_memory_bytes)}${g.driver_version ? ` · ${t("驱动", "Driver")} ${g.driver_version}` : ""}`
    ),
    ...activeDisplays.value.map((d, i) =>
      `${t("显示器", "Display")} ${i + 1}: ${d.width}x${d.height} @ ${d.refresh_hz}Hz (${d.bits_per_pel}-bit)${d.is_primary ? ` [${t("主屏", "Primary")}]` : ""}`
    ),
    "",
    `[${t("主板与固件", "Motherboard & Firmware")}]`,
    `${t("主板", "Board")}: ${[b.board_manufacturer, b.board_product, b.board_version].filter(Boolean).join(" ") || "—"}`,
    `BIOS: ${joinDots([b.bios_vendor, b.bios_version, b.bios_date]) || "—"}`,
    `${t("固件 / 安全", "Firmware")}: ${b.firmware_type || "—"} · Secure Boot: ${b.secure_boot === null ? "—" : b.secure_boot ? "ON" : "OFF"}`,
    "",
    `[${t("物理硬盘", "Physical Storage")}]`,
    ...r.disks.map((d) =>
      `Disk ${d.index}: ${d.model}${d.size_bytes ? ` (${formatBytes(d.size_bytes)})` : ""} [${d.bus_type} ${d.media_type}]${d.firmware ? ` FW ${d.firmware}` : ""}${d.temperature_c !== null ? ` ${d.temperature_c}°C` : ""}`
    ),
    ...(r.network.length ? [
      "",
      `[${t("网络适配器", "Network Adapters")}]`,
      ...r.network.map((n) => `${n.name} (${n.kind}): ${n.description} · ${n.ipv4 || "—"} · ${n.mac_address || "—"}`),
    ] : []),
  ].filter((line, idx, arr) => !(line === "" && arr[idx - 1] === ""));

  try {
    await navigator.clipboard.writeText(lines.join("\n"));
    copied.value = true;
    window.setTimeout(() => { copied.value = false; }, 1800);
  } catch {}
}

onMounted(async () => {
  await pollHardware();
  if (!disposed) pollTimer = window.setTimeout(pollLive, 2000);
});

onUnmounted(() => {
  disposed = true;
  if (reportTimer !== null) window.clearTimeout(reportTimer);
  if (pollTimer !== null) window.clearTimeout(pollTimer);
});

watch(
  [report, () => props.locale],
  () => {
    const r = report.value;
    if (!r) { aiDeviceState.value = null; return; }
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    const add = (item: Omit<AiContextItem, "id">, meta: AiLocalItemMeta) => {
      const id = items.length + 1;
      items.push({ id, ...item });
      localMeta[id] = meta;
    };

    add(
      { label: r.cpu.brand, category: "cpu", count: r.cpu.logical_threads, detail: `${r.cpu.physical_cores}C/${r.cpu.logical_threads}T · ${cpuFreqSummary.value} · ${cpuCacheSummary.value}` },
      { title: t("处理器", "Processor"), subtitle: r.cpu.brand, metricText: `${currentCpuPct.value.toFixed(0)}%` }
    );
    add(
      { label: `${formatBytes(r.memory.total_bytes)} RAM`, category: "memory", size_mib: toMiB(r.memory.total_bytes), risk_tag: currentMemPct.value > 80 ? "high_usage" : "normal", detail: `load ${currentMemPct.value}% · ${memSpecSummary.value} · slots ${r.memory.used_slots}/${r.memory.total_slots}` },
      { title: t("内存", "Memory"), subtitle: memSpecSummary.value, metricText: `${currentMemPct.value}%` }
    );
    for (const g of r.gpus.slice(0, 3)) {
      add(
        { label: g.name, category: "gpu", size_mib: toMiB(g.dedicated_vram_bytes), detail: `VRAM ${formatBytes(g.dedicated_vram_bytes)} · shared ${formatBytes(g.shared_memory_bytes)}` },
        { title: g.name, subtitle: t("图形适配器", "GPU"), metricText: formatBytes(g.dedicated_vram_bytes) }
      );
    }
    for (const d of r.disks.slice(0, 6)) {
      add(
        {
          label: `Disk ${d.index} (${d.bus_type} ${d.media_type})`,
          category: "storage",
          size_mib: toMiB(d.size_bytes),
          risk_tag: d.temperature_c !== null && d.temperature_c >= (d.warning_temp_c ?? 55) ? "warm" : "normal",
          detail: joinDots([
            d.trim_enabled === true ? "TRIM on" : d.trim_enabled === false ? "TRIM off" : "",
            d.temperature_c !== null ? `${d.temperature_c}C${d.warning_temp_c ? ` (warn ${d.warning_temp_c}C)` : ""}` : "",
          ]),
        },
        { title: `D${d.index} · ${d.model}`, subtitle: `${d.bus_type} · ${d.media_type}`, metricText: formatBytes(d.size_bytes) }
      );
    }

    const security = joinDots([
      r.board.firmware_type,
      r.board.secure_boot === true ? "SecureBoot On" : r.board.secure_boot === false ? "SecureBoot Off" : "",
      r.board.tpm_present === true && "TPM",
    ]);
    const primary = activeDisplays.value.find((d) => d.is_primary) ?? activeDisplays.value[0];
    aiDeviceState.value = {
      fingerprint: `${r.cpu.brand}:${r.memory.total_bytes}:${r.gpus.length}:${r.disks.length}:${props.locale}`,
      summaryMetrics: [
        { key: t("系统", "OS"), value: `${r.os.product_name} ${r.os.display_version}` },
        { key: "CPU", value: `${r.cpu.physical_cores}C / ${r.cpu.logical_threads}T` },
        { key: t("内存", "RAM"), value: `${formatBytes(r.memory.total_bytes)} (${currentMemPct.value}%)` },
        ...(currentCommitTotal.value > 0 ? [{ key: t("已提交内存", "Commit"), value: `${formatBytes(currentCommitUsed.value)} / ${formatBytes(currentCommitTotal.value)}` }] : []),
        { key: t("硬盘 / 显卡", "Disks / GPU"), value: `${r.disks.length} / ${r.gpus.length}` },
        ...(primary ? [{ key: t("主屏", "Display"), value: `${primary.width}x${primary.height} @ ${primary.refresh_hz}Hz` }] : []),
        ...(security ? [{ key: t("固件安全", "Firmware"), value: security }] : []),
      ],
      items,
      localMeta,
    };
  },
  { immediate: true }
);
</script>

<template>
  <div class="hw-layout cd-fade-in">
    <div v-if="errMsg" class="cd-inline-note cd-error" role="alert">{{ errMsg }}</div>

    <template v-if="loading && !report">
      <div class="hw-card hw-hero">
        <div class="space-y-2 flex-1"><div class="cd-skeleton h-4 w-56" /><div class="cd-skeleton h-3 w-80" /></div>
      </div>
      <div class="hw-grid-2"><div class="hw-card h-44 cd-skeleton" /><div class="hw-card h-44 cd-skeleton" /></div>
      <div class="hw-grid-2"><div class="hw-card h-40 cd-skeleton" /><div class="hw-card h-40 cd-skeleton" /></div>
    </template>

    <template v-else-if="report">
      <section class="hw-card hw-hero">
        <div class="hw-hero-main">
          <span class="hw-icon-badge hw-icon-lg hw-icon-accent"><Icon name="monitor" :size="17" /></span>
          <div class="min-w-0 flex-1">
            <div class="hw-hero-title-row"><h2 class="hw-wrap-text">{{ deviceTitle }}</h2></div>
            <p class="hw-hero-sub hw-wrap-text">
              <span>{{ report.os.product_name }} {{ report.os.display_version }}</span>
              · {{ t("已运行", "Uptime") }} <span class="hw-val-accent cd-code">{{ formatUptime(currentUptime) }}</span>
            </p>
          </div>
        </div>
        <div class="hw-hero-actions">
          <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="copySpecs">
            <Icon :name="copied ? 'check' : 'clipboard'" :size="13" />
            <span>{{ copied ? t("已复制", "Copied") : t("复制配置", "Copy specs") }}</span>
          </button>
        </div>
      </section>

      <section class="hw-grid-2">
        <article class="hw-card">
          <div class="hw-card-head hw-card-head-top">
            <div class="hw-card-title hw-card-title-top">
              <span class="hw-icon-badge hw-icon-accent"><Icon name="cpu" :size="14" /></span>
              <div class="min-w-0 flex-1">
                <h3>{{ t("处理器", "Processor") }}</h3>
                <p class="hw-card-headline hw-wrap-text">{{ report.cpu.brand }}</p>
              </div>
            </div>
            <span class="hw-metric-pct cd-code" :class="metricTone(currentCpuPct)[1]">{{ currentCpuPct.toFixed(0) }}%</span>
          </div>
          <div class="hw-bar-track">
            <div class="hw-bar-fill" :style="{ width: `${Math.min(100, Math.max(2, currentCpuPct))}%`, background: metricTone(currentCpuPct)[0] }" />
          </div>
          <dl class="hw-kv">
            <div>
              <dt>{{ t("核心 / 线程", "Cores / Threads") }}</dt>
              <dd class="cd-code">
                <span class="hw-val-accent">{{ report.cpu.physical_cores }} {{ t("核", "C") }}</span>
                <span class="cd-muted"> / </span><span>{{ report.cpu.logical_threads }} {{ t("线程", "T") }}</span>
                <span v-if="report.cpu.performance_cores && report.cpu.efficiency_cores" class="cd-muted"> ({{ report.cpu.performance_cores }}P + {{ report.cpu.efficiency_cores }}E)</span>
              </dd>
            </div>
            <div>
              <dt>{{ t("时钟频率", "Clock speed") }}</dt>
              <dd class="cd-code">
                <template v-if="cpuBaseClock && cpuMaxClock">
                  <span>{{ cpuBaseClock }}</span><span class="cd-muted"> / {{ t("睿频", "Max") }} </span><span class="hw-val-info">{{ cpuMaxClock }}</span>
                </template>
                <span v-else class="hw-val-info">{{ cpuBaseClock || cpuMaxClock || "—" }}</span>
              </dd>
            </div>
            <div>
              <dt>{{ t("多级缓存", "Cache") }}</dt>
              <dd class="cd-code">
                <template v-if="report.cpu.l1_cache_kb || report.cpu.l2_cache_kb || report.cpu.l3_cache_kb">
                  <span v-if="report.cpu.l1_cache_kb" class="cd-muted">L1 {{ formatCacheKb(report.cpu.l1_cache_kb) }}</span>
                  <span v-if="report.cpu.l1_cache_kb && report.cpu.l2_cache_kb" class="cd-muted"> · </span>
                  <span v-if="report.cpu.l2_cache_kb">L2 {{ formatCacheKb(report.cpu.l2_cache_kb) }}</span>
                  <span v-if="(report.cpu.l1_cache_kb || report.cpu.l2_cache_kb) && report.cpu.l3_cache_kb" class="cd-muted"> · </span>
                  <span v-if="report.cpu.l3_cache_kb" class="hw-val-accent">L3 {{ formatCacheKb(report.cpu.l3_cache_kb) }}</span>
                </template>
                <span v-else class="cd-muted">—</span>
              </dd>
            </div>
            <div>
              <dt>{{ t("架构 / 虚拟化", "Arch / Virt") }}</dt>
              <dd class="cd-code">
                <span>{{ joinDots([report.cpu.architecture, report.cpu.socket]) || "—" }}</span>
                <template v-if="report.cpu.virtualization_enabled !== null">
                  <span class="cd-muted"> · </span>
                  <span :class="report.cpu.virtualization_enabled ? 'hw-val-ok' : 'cd-muted'">
                    {{ report.cpu.virtualization_enabled ? t("虚拟化已开", "VT On") : t("虚拟化未开", "VT Off") }}
                  </span>
                </template>
              </dd>
            </div>
          </dl>
        </article>

        <article class="hw-card">
          <div class="hw-card-head hw-card-head-top">
            <div class="hw-card-title hw-card-title-top">
              <span class="hw-icon-badge hw-icon-accent"><Icon name="memory" :size="14" /></span>
              <div class="min-w-0 flex-1">
                <h3>{{ t("内存", "Memory") }}</h3>
                <p class="hw-card-headline cd-code hw-wrap-text">
                  <span :class="metricTone(currentMemPct)[1]">{{ formatBytes(currentMemUsed) }}</span>
                  <span class="cd-muted"> / {{ formatBytes(currentMemTotal) }}</span>
                </p>
              </div>
            </div>
            <span class="hw-metric-pct cd-code" :class="metricTone(currentMemPct)[1]">{{ currentMemPct }}%</span>
          </div>
          <div class="hw-bar-track">
            <div class="hw-bar-fill" :style="{ width: `${Math.min(100, Math.max(2, currentMemPct))}%`, background: metricTone(currentMemPct)[0] }" />
          </div>
          <dl class="hw-kv">
            <div><dt>{{ t("可用内存", "Available") }}</dt><dd class="cd-code hw-val-ok">{{ formatBytes(currentMemAvail) }}</dd></div>
            <div><dt>{{ t("已提交", "Committed") }}</dt><dd class="cd-code">{{ currentCommitTotal > 0 ? `${formatBytes(currentCommitUsed)} / ${formatBytes(currentCommitTotal)}` : "—" }}</dd></div>
            <div>
              <dt>{{ t("内存插槽", "DIMM slots") }}</dt>
              <dd class="cd-code">
                <template v-if="report.memory.total_slots > 0"><span class="hw-val-accent">{{ report.memory.used_slots }}</span><span class="cd-muted"> / {{ report.memory.total_slots }} {{ t("已用", "used") }}</span></template>
                <span v-else class="cd-muted">—</span>
              </dd>
            </div>
            <div>
              <dt>{{ t("规格 / 速率", "Type / Speed") }}</dt>
              <dd class="cd-code">
                <template v-if="memTypeText || memSpeedText">
                  <span v-if="memTypeText">{{ memTypeText }}</span>
                  <span v-if="memTypeText && memSpeedText" class="cd-muted"> · </span>
                  <span v-if="memSpeedText" class="hw-val-info">{{ memSpeedText }}</span>
                </template>
                <span v-else class="cd-muted">—</span>
              </dd>
            </div>
          </dl>
        </article>
      </section>

      <section class="hw-grid-2">
        <article class="hw-card">
          <div class="hw-card-head hw-card-head-sm">
            <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="board" :size="14" /></span><h3>{{ t("主板与固件", "Motherboard & Firmware") }}</h3></div>
          </div>
          <dl class="hw-kv">
            <div v-for="[k, v, cls] in boardRows" :key="k"><dt>{{ k }}</dt><dd :class="cls">{{ v }}</dd></div>
            <div>
              <dt>{{ t("引导与安全", "Boot & Security") }}</dt>
              <dd class="cd-code">
                <span v-if="report.board.firmware_type" class="hw-val-info">{{ report.board.firmware_type }}</span>
                <template v-if="report.board.secure_boot !== null">
                  <span v-if="report.board.firmware_type" class="cd-muted"> · </span>
                  <span :class="report.board.secure_boot ? 'hw-val-ok' : 'hw-val-warn'">{{ report.board.secure_boot ? t("安全启动开", "SB On") : t("安全启动关", "SB Off") }}</span>
                </template>
                <template v-if="report.board.tpm_present === true"><span class="cd-muted"> · </span><span class="hw-val-ok">TPM</span></template>
                <span v-if="!report.board.firmware_type && report.board.secure_boot === null && !report.board.tpm_present" class="cd-muted">—</span>
              </dd>
            </div>
          </dl>
        </article>

        <article class="hw-card">
          <div class="hw-card-head hw-card-head-sm">
            <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="windows" :size="14" /></span><h3>{{ t("操作系统", "Operating System") }}</h3></div>
            <span class="hw-head-meta" :class="report.os.is_elevated ? 'hw-val-warn' : 'cd-muted'">{{ report.os.is_elevated ? t("管理员权限", "Elevated") : t("标准权限", "Standard") }}</span>
          </div>
          <dl class="hw-kv">
            <div>
              <dt>{{ t("版本 / 内部号", "Version / Build") }}</dt>
              <dd class="cd-code">
                <span v-if="report.os.display_version" class="hw-val-info">{{ report.os.display_version }}</span>
                <span v-if="report.os.display_version && report.os.build_number" class="cd-muted"> · </span>
                <span v-if="report.os.build_number">{{ report.os.build_number }}</span>
                <span v-if="!report.os.display_version && !report.os.build_number" class="cd-muted">—</span>
              </dd>
            </div>
            <div v-for="[k, v, cls] in osRows" :key="k"><dt>{{ k }}</dt><dd :class="cls">{{ v }}</dd></div>
            <div>
              <dt>{{ t("电源计划", "Power plan") }}</dt>
              <dd><span class="hw-val-accent">{{ localize(report.os.power_plan, POWER_ZH, "—") }}</span><span v-if="report.os.locale" class="cd-muted cd-code"> · {{ report.os.locale }}</span></dd>
            </div>
          </dl>
        </article>
      </section>

      <section class="hw-card hw-card-table">
        <div class="hw-card-head hw-card-table-head">
          <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="monitor" :size="14" /></span><h3>{{ t("显卡与显示", "Graphics & Display") }}</h3></div>
          <span class="hw-head-meta cd-code">{{ report.gpus.length }} GPU · {{ activeDisplays.length }} {{ t("屏", "display") }}</span>
        </div>
        <div v-if="report.gpus.length" class="overflow-x-auto">
          <table class="cd-data-table cd-data-table-compact hw-disk-table hw-wrap-table">
            <thead><tr><th>{{ t("图形适配器", "Graphics adapter") }}</th><th class="cd-number">{{ t("专用显存", "VRAM") }}</th><th class="cd-number">{{ t("共享内存", "Shared") }}</th><th>{{ t("驱动版本", "Driver") }}</th><th class="cd-number">PCI ID</th></tr></thead>
            <tbody>
              <tr v-for="(g, i) in report.gpus" :key="i">
                <td class="font-medium">{{ g.name }}</td>
                <td class="cd-number cd-code hw-val-info hw-nowrap">{{ formatBytes(g.dedicated_vram_bytes) }}</td>
                <td class="cd-number cd-code cd-muted hw-nowrap">{{ formatBytes(g.shared_memory_bytes) }}</td>
                <td class="cd-code"><div>{{ g.driver_version || "—" }}</div><div v-if="g.driver_date" class="hw-cell-sub">{{ g.driver_date }}</div></td>
                <td class="cd-number cd-code cd-muted hw-nowrap">{{ pciId(g.vendor_id, g.device_id) || "—" }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-else class="hw-empty-pad cd-muted text-xs">{{ t("未检测到显卡适配器", "No GPU adapter detected") }}</p>

        <div v-if="activeDisplays.length" class="overflow-x-auto" :style="report.gpus.length ? { borderTop: '1px solid var(--cd-border)' } : undefined">
          <table class="cd-data-table cd-data-table-compact hw-disk-table hw-wrap-table">
            <thead><tr><th>{{ t("活动显示器", "Active display") }}</th><th class="cd-number">{{ t("分辨率", "Resolution") }}</th><th class="cd-number">{{ t("刷新率", "Refresh") }}</th><th class="cd-number">{{ t("色深", "Depth") }}</th><th class="cd-number">{{ t("缩放", "Scale") }}</th></tr></thead>
            <tbody>
              <tr v-for="(d, idx) in activeDisplays" :key="idx">
                <td><strong class="font-medium">{{ d.name || `Display ${idx + 1}` }}</strong><span v-if="d.is_primary" class="hw-val-ok text-[11px] ml-2 hw-nowrap">{{ t("主屏", "Primary") }}</span></td>
                <td class="cd-number cd-code hw-val-accent hw-nowrap">{{ d.width }}×{{ d.height }}</td>
                <td class="cd-number cd-code hw-val-info hw-nowrap">{{ d.refresh_hz }} Hz</td>
                <td class="cd-number cd-code cd-muted hw-nowrap">{{ d.bits_per_pel ? `${d.bits_per_pel}-bit` : "—" }}</td>
                <td class="cd-number cd-code hw-nowrap">{{ displayScale(d.scale_percent, d.is_primary) || "—" }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <section v-if="report.memory.modules.length" class="hw-card hw-card-table">
        <div class="hw-card-head hw-card-table-head">
          <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="memory" :size="14" /></span><h3>{{ t("内存模组", "Memory Modules") }}</h3></div>
          <span class="hw-head-meta cd-code">{{ report.memory.modules.length }} {{ t("条", "modules") }}<template v-if="report.memory.total_slots > 0"> · {{ report.memory.used_slots }}/{{ report.memory.total_slots }} {{ t("插槽", "slots") }}</template></span>
        </div>
        <div class="overflow-x-auto">
          <table class="cd-data-table cd-data-table-compact hw-disk-table hw-wrap-table">
            <thead><tr><th>{{ t("插槽", "Slot") }}</th><th>{{ t("容量 / 规格", "Size / Type") }}</th><th class="cd-number">{{ t("速率", "Speed") }}</th><th>{{ t("厂商与料号", "Vendor / Part") }}</th><th class="cd-number">{{ t("形态 / 电压", "Form / Voltage") }}</th></tr></thead>
            <tbody>
              <tr v-for="(m, idx) in report.memory.modules" :key="idx">
                <td class="cd-code"><div>{{ m.locator || m.bank_locator || `Slot ${idx + 1}` }}</div><div v-if="m.locator && m.bank_locator && m.bank_locator !== m.locator" class="hw-cell-sub">{{ m.bank_locator }}</div></td>
                <td class="cd-code hw-nowrap"><span class="hw-val-accent">{{ m.size_mb >= 1024 ? `${Math.round(m.size_mb / 1024)} GB` : `${m.size_mb} MB` }}</span><span v-if="m.memory_type" class="cd-muted"> · {{ m.memory_type }}</span></td>
                <td class="cd-number cd-code hw-val-info hw-nowrap">{{ m.speed_mhz ? `${m.speed_mhz} MT/s` : "—" }}</td>
                <td class="cd-code"><div v-if="m.manufacturer">{{ m.manufacturer }}</div><div v-if="m.part_number" :class="m.manufacturer ? 'hw-cell-sub' : ''">{{ m.part_number }}</div><div v-if="!m.manufacturer && !m.part_number" class="cd-muted">—</div></td>
                <td class="cd-number cd-code cd-muted">
                  <div v-if="m.form_factor">{{ m.form_factor }}</div>
                  <div v-if="m.data_width_bits || m.configured_voltage_mv" :class="m.form_factor ? 'hw-cell-sub' : ''">{{ joinDots([m.data_width_bits && `${m.data_width_bits}-bit`, m.configured_voltage_mv && `${(m.configured_voltage_mv / 1000).toFixed(2)}V`]) }}</div>
                  <div v-if="!m.form_factor && !m.data_width_bits && !m.configured_voltage_mv">—</div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <section class="hw-card hw-card-table">
        <div class="hw-card-head hw-card-table-head">
          <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="disk" :size="14" /></span><h3>{{ t("物理硬盘", "Physical Storage") }}</h3></div>
          <span class="hw-head-meta cd-code">{{ report.disks.length }} {{ t("块设备", "drives") }}</span>
        </div>
        <p v-if="!report.disks.length" class="hw-empty-pad cd-muted text-xs">{{ t("未读取到物理硬盘信息", "No physical drives detected") }}</p>
        <div v-else class="overflow-x-auto">
          <table class="cd-data-table cd-data-table-compact hw-disk-table hw-wrap-table">
            <thead><tr><th>{{ t("型号与序列号", "Model & Serial") }}</th><th class="cd-number">{{ t("容量", "Capacity") }}</th><th>{{ t("接口 / 介质", "Bus / Media") }}</th><th>{{ t("固件 / 扇区", "Firmware / Sector") }}</th><th class="cd-number">{{ t("TRIM / 温度", "TRIM / Temp") }}</th></tr></thead>
            <tbody>
              <tr v-for="d in report.disks" :key="d.index">
                <td>
                  <div><span class="cd-code cd-muted mr-1.5">D{{ d.index }}</span><span class="font-medium" style="color: var(--cd-ink)">{{ d.model }}</span><span v-if="d.removable" class="hw-val-info ml-1.5 text-[11px] hw-nowrap">{{ t("可移动", "USB") }}</span></div>
                  <div v-if="d.serial_number" class="hw-cell-sub cd-code">SN {{ d.serial_number }}</div>
                </td>
                <td class="cd-number cd-code hw-val-accent hw-nowrap">{{ d.size_bytes > 0 ? formatBytes(d.size_bytes) : "—" }}</td>
                <td class="cd-code"><div v-if="d.bus_type" class="hw-val-info">{{ d.bus_type }}</div><div v-if="d.media_type" :class="d.bus_type ? 'hw-cell-sub' : ''">{{ d.media_type }}</div><div v-if="!d.bus_type && !d.media_type" class="cd-muted">—</div></td>
                <td class="cd-code"><div>{{ d.firmware || "—" }}</div><div v-if="formatSectorSize(d.logical_sector_bytes, d.physical_sector_bytes)" class="hw-cell-sub">{{ formatSectorSize(d.logical_sector_bytes, d.physical_sector_bytes) }}</div></td>
                <td class="cd-number cd-code hw-nowrap">
                  <span v-if="d.trim_enabled === true" class="hw-val-ok">TRIM</span>
                  <span v-else-if="d.trim_enabled === false" class="cd-muted">{{ t("无", "Off") }}</span>
                  <span v-if="d.trim_enabled !== null && d.temperature_c !== null" class="cd-muted"> · </span>
                  <span v-if="d.temperature_c !== null" :class="tempToneClass(d.temperature_c, d.warning_temp_c, d.critical_temp_c)" :title="d.warning_temp_c || d.critical_temp_c ? `${t('告警', 'Warn')} ${d.warning_temp_c ?? '—'}°C / ${t('临界', 'Crit')} ${d.critical_temp_c ?? '—'}°C` : undefined">{{ d.temperature_c }}°C</span>
                  <span v-if="d.trim_enabled === null && d.temperature_c === null" class="cd-muted">—</span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <section class="hw-card hw-card-table">
        <div class="hw-card-head hw-card-table-head">
          <div class="hw-card-title"><span class="hw-icon-badge hw-icon-muted"><Icon name="wifi" :size="14" /></span><h3>{{ t("网络与电源", "Network & Power") }}</h3></div>
          <span class="hw-head-meta cd-code"><span class="hw-val-ok">{{ report.network.filter((n) => n.connected).length }}</span> / {{ report.network.length }} {{ t("已连接", "online") }}</span>
        </div>
        <p v-if="!report.network.length" class="hw-empty-pad cd-muted text-xs">{{ t("未检测到活动网络适配器", "No active network adapters") }}</p>
        <div v-else class="overflow-x-auto">
          <table class="cd-data-table cd-data-table-compact hw-disk-table hw-wrap-table">
            <thead><tr><th>{{ t("适配器", "Adapter") }}</th><th>{{ t("类型 / 速率", "Type / Link") }}</th><th>IPv4</th><th class="cd-number">MAC</th></tr></thead>
            <tbody>
              <tr v-for="(net, idx) in report.network" :key="idx">
                <td><div class="hw-net-name"><i class="hw-dot" :data-online="net.connected" /><strong class="font-medium">{{ net.name }}</strong></div><div v-if="net.description" class="hw-cell-sub hw-net-desc">{{ net.description }}</div></td>
                <td class="cd-code"><div>{{ net.kind === "Ethernet" ? t("以太网", "Ethernet") : net.kind }}</div><div v-if="net.speed_mbps" class="hw-cell-sub hw-val-info">{{ formatLinkSpeed(net.speed_mbps) }}</div></td>
                <td class="cd-code" :class="net.ipv4 ? 'hw-val-accent' : 'cd-muted'">{{ net.ipv4 || "—" }}</td>
                <td class="cd-number cd-code cd-muted hw-nowrap">{{ net.mac_address || "—" }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <div v-if="currentBattery" class="hw-power-footer">
          <Icon name="battery" :size="13" class="shrink-0" />
          <span :class="!currentBattery.present || currentBattery.ac_connected || currentBattery.charging ? 'hw-val-ok' : 'hw-val-info'">
            {{ !currentBattery.present ? t("交流电源（无电池）", "AC power (no battery)") : currentBattery.charging ? t("交流电源 · 充电中", "AC · Charging") : currentBattery.ac_connected ? t("交流电源 · 已接通", "AC · Connected") : t("电池供电", "On battery") }}
          </span>
          <template v-if="currentBattery.present && currentBattery.percent !== null">
            <span class="cd-code">
              · <span :class="currentBattery.percent <= 20 && !currentBattery.charging ? 'hw-val-warn' : 'hw-val-accent'">{{ currentBattery.percent }}%</span>
              <span v-if="currentBattery.life_remaining_seconds" class="cd-muted"> ({{ t("约剩", "est.") }} {{ formatUptime(currentBattery.life_remaining_seconds) }})</span>
            </span>
            <span v-if="currentBattery.battery_saver" class="hw-val-warn">· {{ t("省电模式", "Battery saver") }}</span>
          </template>
          <span v-if="currentBattery.chemistry || currentBattery.design_capacity_mwh" class="cd-code cd-muted ml-auto hw-wrap-text">
            {{ joinDots([currentBattery.chemistry, currentBattery.design_capacity_mwh && `${(currentBattery.design_capacity_mwh / 1000).toFixed(1)} Wh`, currentBattery.design_voltage_mv && `${(currentBattery.design_voltage_mv / 1000).toFixed(2)}V`]) }}
          </span>
        </div>
      </section>
    </template>
  </div>
</template>
