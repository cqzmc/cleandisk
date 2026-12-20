import { shallowRef } from "vue";

export interface PreviewFile {
  path: string;
  modified_at?: string | null;
  source?: string;
  session_id?: string;
  id?: number;
}

export const previewState = shallowRef<{ files: PreviewFile[]; index: number } | null>(null);
export function showPreview(files: PreviewFile[], path: string) {
  const index = files.findIndex(f => f.path === path);
  if (index >= 0) previewState.value = { files, index };
}

