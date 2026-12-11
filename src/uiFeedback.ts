import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { IconName } from "./components/Icon.vue";

export type ToastKind = "info" | "ok" | "error";
export type ConfirmTone = "primary" | "warn" | "danger";

export interface ConfirmDialogOptions {
  title: string;
  message: string;
  detail?: string;
  warning?: string;
  confirmText?: string;
  cancelText?: string;
  tone?: ConfirmTone;
  icon?: IconName;
}

export interface ConfirmDialogState extends ConfirmDialogOptions {
  id: number;
}

export interface ToastItem {
  id: number;
  text: string;
  kind: ToastKind;
  durationMs: number;
}

export interface PathMenuAction {
  id: string;
  labelZh: string;
  labelEn: string;
  icon: "folder" | "link" | "copy" | "search" | "broom" | "move";
  run: () => void | Promise<void>;
}

export interface PathMenuState {
  x: number;
  y: number;
  path: string;
  secondaryPath?: string;
  secondaryLabelZh?: string;
  secondaryLabelEn?: string;
  selectDir?: boolean;
  extra?: PathMenuAction[];
  inDialog?: boolean;
}

const DEFAULT_TOAST_MS = 3800;
const ERROR_TOAST_MS = 6000;

let toastSeq = 0;
let confirmSeq = 0;
let confirmResolver: ((accepted: boolean) => void) | null = null;
const toastTimers = new Map<number, number>();

export const toasts = ref<ToastItem[]>([]);
export const pathMenu = ref<PathMenuState | null>(null);
export const confirmState = ref<ConfirmDialogState | null>(null);

export function requestConfirm(options: ConfirmDialogOptions): Promise<boolean> {
  if (confirmResolver) {
    const prev = confirmResolver;
    confirmResolver = null;
    prev(false);
  }
  return new Promise<boolean>((resolve) => {
    confirmResolver = resolve;
    confirmState.value = {
      ...options,
      tone: options.tone ?? "primary",
      id: ++confirmSeq,
    };
  });
}

export function resolveConfirm(accepted: boolean) {
  const resolver = confirmResolver;
  confirmResolver = null;
  confirmState.value = null;
  resolver?.(accepted);
}

export function dismissToast(id: number) {
  const timer = toastTimers.get(id);
  if (timer !== undefined) {
    window.clearTimeout(timer);
    toastTimers.delete(id);
  }
  toasts.value = toasts.value.filter((item) => item.id !== id);
}

export function pauseToast(id: number) {
  const timer = toastTimers.get(id);
  if (timer !== undefined) {
    window.clearTimeout(timer);
    toastTimers.delete(id);
  }
}

export function resumeToast(id: number, delayMs = 2000) {
  if (!toasts.value.some((item) => item.id === id)) return;
  pauseToast(id);
  toastTimers.set(
    id,
    window.setTimeout(() => dismissToast(id), delayMs)
  );
}

export function pushToast(
  text: string,
  kind: ToastKind = "info",
  durationMs?: number
): number {
  const trimmed = text.trim();
  if (!trimmed) return 0;
  const id = ++toastSeq;
  const ms = durationMs ?? (kind === "error" ? ERROR_TOAST_MS : DEFAULT_TOAST_MS);
  // Keep stack lean (max 3 visible)
  while (toasts.value.length >= 3) {
    dismissToast(toasts.value[0].id);
  }
  toasts.value = [...toasts.value, { id, text: trimmed, kind, durationMs: ms }];
  if (ms > 0) {
    toastTimers.set(
      id,
      window.setTimeout(() => dismissToast(id), ms)
    );
  }
  return id;
}

export function openPathMenu(
  event: MouseEvent,
  path: string,
  options?: {
    secondaryPath?: string;
    secondaryLabelZh?: string;
    secondaryLabelEn?: string;
    selectDir?: boolean;
    extra?: PathMenuAction[];
    inDialog?: boolean;
  }
) {
  const cleaned = path.trim();
  if (!cleaned) return;
  event.preventDefault();
  event.stopPropagation();
  const menuW = 204;
  const approxItems =
    2 + (options?.secondaryPath ? 1 : 0) + (options?.extra?.length ?? 0);
  const menuH = approxItems * 32 + 14;
  const x = Math.max(8, Math.min(event.clientX, window.innerWidth - menuW - 8));
  const y = Math.max(8, Math.min(event.clientY, window.innerHeight - menuH - 8));
  pathMenu.value = {
    x,
    y,
    path: cleaned,
    ...options,
  };
}

export function closePathMenu() {
  pathMenu.value = null;
}

export async function revealInExplorer(
  path: string,
  locale: "zh" | "en",
  selectItem?: boolean
) {
  try {
    await invoke("open_in_explorer", {
      path,
      selectItem: selectItem ?? null,
    });
  } catch (e) {
    pushToast(
      locale === "zh" ? `无法打开位置：${String(e)}` : `Cannot open location: ${String(e)}`,
      "error"
    );
  }
}

export async function copyPath(path: string, locale: "zh" | "en") {
  try {
    await navigator.clipboard.writeText(path);
    pushToast(locale === "zh" ? "已复制路径" : "Path copied", "ok", 2200);
  } catch {
    pushToast(locale === "zh" ? "复制失败" : "Copy failed", "error", 2800);
  }
}
