import type { RiskTier, RuleCategory, VolumeInfo } from "./types";

export type DriveSpaceLevel = "ok" | "medium" | "high" | "critical";

const GIB = 1024 * 1024 * 1024;

export function driveSpaceLevel(
  volume: Pick<VolumeInfo, "free_percent" | "free_bytes" | "total_bytes">
): DriveSpaceLevel {
  if (volume.free_percent < 10 || (volume.total_bytes >= 64 * GIB && volume.free_bytes < 10 * GIB)) {
    return "critical";
  }
  if (volume.free_percent < 20 || (volume.total_bytes >= 128 * GIB && volume.free_bytes < 25 * GIB)) {
    return "high";
  }
  if (volume.free_percent < 35) {
    return "medium";
  }
  return "ok";
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx++;
  }
  return `${val >= 100 || idx === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`;
}

export function formatSignedBytes(bytes: number): string {
  if (bytes === 0) return "0 B";
  return `${bytes > 0 ? "+" : "-"}${formatBytes(Math.abs(bytes))}`;
}

export interface TierMeta {
  bgVar: string;
  inkVar: string;
  lightFill: string;
  lightBorder: string;
  lightText: string;
  darkFill: string;
  darkBorder: string;
  darkText: string;
  labelZh: string;
  labelEn: string;
  descZh: string;
  descEn: string;
  shortZh: string;
  shortEn: string;
}

export const TIER_META: Record<RiskTier, TierMeta> = {
  L0: {
    bgVar: "var(--cd-danger-bg)",
    inkVar: "var(--cd-danger-ink)",
    lightFill: "#FCE8E8",
    lightBorder: "#F5C2C2",
    lightText: "#8C2323",
    darkFill: "#3B1F24",
    darkBorder: "#7F3943",
    darkText: "#FCA5A5",
    labelZh: "锁定",
    labelEn: "Locked",
    descZh: "系统保护对象，禁止清理",
    descEn: "Protected system object",
    shortZh: "L0",
    shortEn: "L0",
  },
  L1: {
    bgVar: "var(--cd-danger-bg)",
    inkVar: "var(--cd-danger-ink)",
    lightFill: "#FEECEC",
    lightBorder: "#F6C4C4",
    lightText: "#9E2424",
    darkFill: "#3A1F24",
    darkBorder: "#7F3943",
    darkText: "#FCA5A5",
    labelZh: "高风险",
    labelEn: "High",
    descZh: "系统组件或只读审计，仅通过官方工具维护",
    descEn: "System component or audit; official tools only",
    shortZh: "L1",
    shortEn: "L1",
  },
  L2: {
    bgVar: "var(--cd-caution-bg, #FEF0E3)",
    inkVar: "var(--cd-caution-ink, #C2410C)",
    lightFill: "#FEF0E3",
    lightBorder: "#F6CBA4",
    lightText: "#9A3412",
    darkFill: "#3B2418",
    darkBorder: "#854524",
    darkText: "#FDBA74",
    labelZh: "谨慎",
    labelEn: "Caution",
    descZh: "云盘、虚拟磁盘或系统备份，需按专项流程处理",
    descEn: "Cloud, virtual disk, or OS backup; use guided workflow",
    shortZh: "L2",
    shortEn: "L2",
  },
  L3: {
    bgVar: "var(--cd-warn-bg)",
    inkVar: "var(--cd-warn-ink)",
    lightFill: "#FEF3D6",
    lightBorder: "#F3D392",
    lightText: "#925408",
    darkFill: "#3B2D18",
    darkBorder: "#7D5D28",
    darkText: "#FCD34D",
    labelZh: "中风险",
    labelEn: "Medium",
    descZh: "可清理缓存或日志，清理后按需重建",
    descEn: "Cleanable cache/logs; rebuilt on demand",
    shortZh: "L3",
    shortEn: "L3",
  },
  L4: {
    bgVar: "var(--cd-ok-bg)",
    inkVar: "var(--cd-ok-ink)",
    lightFill: "#E3F7EC",
    lightBorder: "#B4E6CB",
    lightText: "#166534",
    darkFill: "#193628",
    darkBorder: "#2E6E4E",
    darkText: "#86EFAC",
    labelZh: "低风险",
    labelEn: "Low",
    descZh: "临时缓存文件，可安全清理",
    descEn: "Temporary cache; safe to clean",
    shortZh: "L4",
    shortEn: "L4",
  },
  L5: {
    bgVar: "var(--cd-neutral-bg)",
    inkVar: "var(--cd-neutral-ink)",
    lightFill: "#EEF0F4",
    lightBorder: "#D8DCE4",
    lightText: "#374151",
    darkFill: "#23262E",
    darkBorder: "#3F4554",
    darkText: "#CBD5E1",
    labelZh: "待确认",
    labelEn: "Manual",
    descZh: "用户数据，清理前请核实",
    descEn: "User data; verify before cleaning",
    shortZh: "L5",
    shortEn: "L5",
  },
};

export const CATEGORY_LABELS: Record<RuleCategory, { zh: string; en: string }> = {
  system_core: { zh: "系统文件", en: "System" },
  windows_update: { zh: "系统更新", en: "System Update" },
  system_temp: { zh: "系统临时", en: "System Temp" },
  ms365_accounts: { zh: "邮件与账号", en: "Mail & Accounts" },
  cloud_sync: { zh: "云盘同步", en: "Cloud Sync" },
  ai_agent: { zh: "AI 与效率工具", en: "AI & Productivity" },
  dev_toolchain: { zh: "开发工具", en: "Developer Tools" },
  browser_cache: { zh: "浏览器缓存", en: "Browser Cache" },
  desktop_app: { zh: "桌面应用", en: "Desktop Apps" },
  unknown_large: { zh: "其他文件", en: "Other Files" },
};
