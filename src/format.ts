import type { RiskTier, RuleCategory } from "./types";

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
    labelZh: "系统保护",
    labelEn: "Protected",
    shortZh: "L0",
    shortEn: "L0",
  },
  L1: {
    bgVar: "var(--cd-violet-bg)",
    inkVar: "var(--cd-violet-ink)",
    lightFill: "#EFEBFD",
    lightBorder: "#D3C7FA",
    lightText: "#4F2AA6",
    darkFill: "#2A2242",
    darkBorder: "#5B4894",
    darkText: "#C4B5FD",
    labelZh: "系统组件",
    labelEn: "OS API",
    shortZh: "L1",
    shortEn: "L1",
  },
  L2: {
    bgVar: "var(--cd-warn-bg)",
    inkVar: "var(--cd-warn-ink)",
    lightFill: "#FDF1D6",
    lightBorder: "#F3D392",
    lightText: "#8F4A08",
    darkFill: "#3B2D18",
    darkBorder: "#7D5D28",
    darkText: "#FCD34D",
    labelZh: "账号云盘",
    labelEn: "Cloud/Acct",
    shortZh: "L2",
    shortEn: "L2",
  },
  L3: {
    bgVar: "var(--cd-info-bg)",
    inkVar: "var(--cd-info-ink)",
    lightFill: "#E5F0FE",
    lightBorder: "#BDD7FB",
    lightText: "#184CA8",
    darkFill: "#1C2E4A",
    darkBorder: "#345C96",
    darkText: "#93C5FD",
    labelZh: "开发缓存",
    labelEn: "Dev & AI",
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
    labelZh: "安全清理",
    labelEn: "Safe Temp",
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
    labelZh: "用户数据",
    labelEn: "User Data",
    shortZh: "L5",
    shortEn: "L5",
  },
};

export const CATEGORY_LABELS: Record<RuleCategory, { zh: string; en: string }> = {
  system_core: { zh: "系统文件", en: "System" },
  windows_update: { zh: "系统更新", en: "System Update" },
  system_temp: { zh: "临时文件", en: "Temp Files" },
  ms365_accounts: { zh: "邮件与账号", en: "Mail & Accounts" },
  cloud_sync: { zh: "云盘同步", en: "Cloud Sync" },
  ai_agent: { zh: "效率工具", en: "Productivity" },
  dev_toolchain: { zh: "开发工具", en: "Developer Tools" },
  browser_cache: { zh: "浏览器缓存", en: "Browser Cache" },
  desktop_app: { zh: "应用程序", en: "Applications" },
  unknown_large: { zh: "其他文件", en: "Other Files" },
};
