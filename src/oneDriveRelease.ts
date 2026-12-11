import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { requestConfirm } from "./uiFeedback";
import type { DehydrationReport } from "./types";

export const oneDriveReleaseBusy = ref(false);

export async function releaseOneDriveFiles(
  path: string,
  minAgeDays: number,
  dryRun: boolean,
  locale: "zh" | "en",
  onStart: () => void,
): Promise<DehydrationReport | null> {
  if (oneDriveReleaseBusy.value) return null;
  if (!dryRun) {
    const t = (zh: string, en: string) => (locale === "zh" ? zh : en);
    const confirmed = await requestConfirm({
      title: t("释放 OneDrive 本地空间", "Free Up OneDrive Local Space"),
      message: t(
        `将超过 ${minAgeDays} 天未改动的本地文件转为云占位符，云端文件保持不变，需要时双击即可自动下载。`,
        `Convert local files inactive for ${minAgeDays}+ days into cloud placeholders. Cloud copies stay intact and download on demand.`
      ),
      detail: path,
      confirmText: t("开始释放", "Free space"),
      cancelText: t("取消", "Cancel"),
      tone: "primary",
      icon: "cloud",
    });
    if (!confirmed || oneDriveReleaseBusy.value) return null;
  }
  oneDriveReleaseBusy.value = true;
  try {
    onStart();
    return await invoke<DehydrationReport>("dehydrate_onedrive", { path, minAgeDays, dryRun });
  } finally {
    oneDriveReleaseBusy.value = false;
  }
}
