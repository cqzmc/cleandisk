<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import type { DirNode } from "../types";
import { formatBytes } from "../format";

const props = defineProps<{
  nodes: DirNode[];
  colors: ReadonlyMap<string, string>;
  scopeBytes: number;
  locale: "zh" | "en";
  theme: "light" | "dark";
}>();

const emit = defineEmits<{
  (e: "select", node: DirNode): void;
}>();

interface Tile {
  node: DirNode | null;
  value: number;
}

interface RectItem extends Tile {
  x: number;
  y: number;
  w: number;
  h: number;
}

const containerRef = ref<HTMLDivElement | null>(null);
const canvasRef = ref<HTMLCanvasElement | null>(null);
const hovered = ref<{ item: RectItem; mouseX: number; mouseY: number } | null>(null);
const rects = ref<RectItem[]>([]);
let resizeObserver: ResizeObserver | null = null;

const weighted = computed<Tile[]>(() => {
  const items = props.nodes
    .map((node) => ({
      node,
      value: node.ondisk_bytes,
    }))
    .filter((i) => !i.node.access_denied && i.value > 0)
    .sort((a, b) => b.value - a.value);
  if (items.length <= 7) return items;
  const otherBytes = items.slice(6).reduce((total, item) => total + item.value, 0);
  return [...items.slice(0, 6), { node: null, value: otherBytes }];
});

const tileName = (tile: Tile) => tile.node?.name ?? (props.locale === "zh" ? "其他目录" : "Other folders");

function layoutBands(width: number, height: number): RectItem[] {
  const items = weighted.value;
  const bytes = items.reduce((total, item) => total + item.value, 0);
  if (!bytes) return [];

  const leading = items.slice(0, 4);
  const bands: RectItem[] = [];
  let x = 0;
  for (const item of leading) {
    const w = (item.value / bytes) * width;
    if (bands.length > 0 && w < 54) break;
    bands.push({ ...item, x, y: 0, w, h: height });
    x += w;
  }
  const tail = items.slice(bands.length).sort((a, b) => b.value - a.value);
  const tailBytes = tail.reduce((total, item) => total + item.value, 0);
  let y = 0;
  for (const item of tail) {
    const h = (item.value / tailBytes) * height;
    bands.push({ ...item, x, y, w: width - x, h });
    y += h;
  }
  return bands;
}

function fitText(ctx: CanvasRenderingContext2D, text: string, maxWidth: number) {
  if (ctx.measureText(text).width <= maxWidth) return text;
  const chars = Array.from(text);
  while (chars.length && ctx.measureText(chars.join("") + "…").width > maxWidth) chars.pop();
  return chars.length ? chars.join("") + "…" : "";
}

function renderCanvas() {
  const canvas = canvasRef.value;
  const container = containerRef.value;
  if (!canvas || !container) return;

  const width = Math.floor(container.clientWidth);
  const height = Math.floor(container.clientHeight);
  if (width < 16 || height < 16) return;
  const dpr = window.devicePixelRatio || 1;
  if (canvas.width !== Math.round(width * dpr) || canvas.height !== Math.round(height * dpr)) {
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
  }
  canvas.style.width = `${width}px`;
  canvas.style.height = `${height}px`;

  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);

  const layout = layoutBands(width, height);
  rects.value = layout;
  const isDark = props.theme === "dark";
  const style = getComputedStyle(container);
  const foreground = style.getPropertyValue("--cd-ink").trim();
  const accent = style.getPropertyValue("--cd-accent").trim();

  for (const r of layout) {
    const pad = 1;
    const bx = r.x + pad;
    const by = r.y + pad;
    const bw = Math.max(0, r.w - pad * 2);
    const bh = Math.max(0, r.h - pad * 2);
    if (bw < 1 || bh < 1) continue;

    const color = (r.node && props.colors.get(r.node.path)) || accent;
    const isHov = hovered.value !== null && hovered.value.item.node === r.node;

    ctx.fillStyle = color;
    ctx.globalAlpha = isHov ? 0.57 : isDark ? 0.44 : 0.38;
    ctx.beginPath();
    ctx.roundRect(bx, by, bw, bh, Math.min(3, bw / 2, bh / 2));
    ctx.fill();

    ctx.globalAlpha = 1;
    if (isHov) {
      ctx.strokeStyle = accent;
      ctx.lineWidth = 1.5;
      ctx.stroke();
    }
    if (bw >= 43 && bh >= 19) {
      const padding = bw > 115 ? 15 : 6;
      const available = bw - padding * 2;
      const large = bw > 115 && bh > 56;
      const textX = bx + padding;
      const line = large ? 20 : 15;
      const center = by + bh / 2;
      const size = formatBytes(r.value);
      const share = props.scopeBytes > 0 ? (r.value / props.scopeBytes) * 100 : 0;
      const detail = `${size} (${share < 0.1 ? "<0.1" : share.toFixed(1)}%)`;
      ctx.fillStyle = foreground;
      ctx.textBaseline = "middle";
      ctx.font = `500 ${large ? 14 : 11}px system-ui, 'Microsoft YaHei', sans-serif`;
      const detailText = ctx.measureText(detail).width <= available ? detail : size;
      const showDetail = bh >= line * 2 && ctx.measureText(detailText).width <= available;
      ctx.font = `650 ${large ? 16 : 11}px system-ui, 'Microsoft YaHei', sans-serif`;
      ctx.fillText(fitText(ctx, tileName(r), available), textX, showDetail ? center - line / 2 : center);
      if (!showDetail) continue;
      ctx.font = `500 ${large ? 14 : 11}px system-ui, 'Microsoft YaHei', sans-serif`;
      ctx.fillText(detailText, textX, center + line / 2);
    }
  }
}

function onMouseMove(e: MouseEvent) {
  const canvas = canvasRef.value;
  if (!canvas) return;
  const bounds = canvas.getBoundingClientRect();
  const mx = e.clientX - bounds.left;
  const my = e.clientY - bounds.top;
  const hit = rects.value.find((r) => mx >= r.x + 1 && mx <= r.x + r.w - 1 && my >= r.y + 1 && my <= r.y + r.h - 1);
  const changed = hovered.value?.item.node !== hit?.node;
  hovered.value = hit ? { item: hit, mouseX: mx, mouseY: my } : null;
  if (changed) renderCanvas();
}

function onMouseLeave() {
  hovered.value = null;
  renderCanvas();
}

function onClick(event: MouseEvent) {
  onMouseMove(event);
  const node = hovered.value?.item.node;
  if (node) emit("select", node);
}

onMounted(() => {
  renderCanvas();
  if (containerRef.value) {
    resizeObserver = new ResizeObserver(() => renderCanvas());
    resizeObserver.observe(containerRef.value);
  }
});

onUnmounted(() => {
  resizeObserver?.disconnect();
});

watch([() => props.nodes, () => props.colors, () => props.scopeBytes, () => props.theme, () => props.locale], () => {
  hovered.value = null;
  renderCanvas();
});
</script>

<template>
  <div
    ref="containerRef"
    class="relative w-full rounded-md overflow-hidden select-none"
  >
    <canvas
      ref="canvasRef"
      class="block"
      :class="{ 'cursor-pointer': hovered?.item.node && !hovered.item.node.is_reparse_point }"
      aria-hidden="true"
      @mousemove="onMouseMove"
      @mouseleave="onMouseLeave"
      @click="onClick"
    />
    <div
      v-if="weighted.length === 0"
      class="absolute inset-0 flex items-center justify-center text-xs"
      style="color: var(--cd-ink-3)"
    >
      {{ locale === "zh" ? "当前目录无可下钻子项" : "No subdirectories at this level" }}
    </div>
    <div
      v-if="hovered"
      class="pointer-events-none absolute z-20 max-w-[calc(100%-16px)] rounded-md border px-2 py-1.5 text-xs"
      :style="{
        background: 'var(--cd-elevated)',
        borderColor: 'var(--cd-border-strong)',
        boxShadow: 'var(--cd-shadow-popover)',
        left: Math.max(8, Math.min(hovered.mouseX + 12, (containerRef?.clientWidth || 260) - 170)) + 'px',
        top: Math.max(8, hovered.mouseY - 64) + 'px',
      }"
    >
      <div class="font-semibold truncate" style="color: var(--cd-ink)">{{ tileName(hovered.item) }}</div>
      <div class="mt-1 flex items-center gap-3 font-mono text-[11px] tabular-nums" style="color: var(--cd-ink-2)">
        <template v-if="hovered.item.node">
          <span>{{ locale === "zh" ? "实占" : "On-Disk" }} {{ formatBytes(hovered.item.node.ondisk_bytes) }}</span>
          <span style="color: var(--cd-ink-3)">{{ formatBytes(hovered.item.node.apparent_bytes) }}</span>
        </template>
        <span v-else>{{ formatBytes(hovered.item.value) }}</span>
      </div>
      <div
        v-if="hovered.item.node && hovered.item.node.cloud_only_files > 0"
        class="mt-1 text-[11px]"
        style="color: var(--cd-warn-ink)"
      >
        {{ locale === "zh" ? `${hovered.item.node.cloud_only_files} 个云端占位` : `${hovered.item.node.cloud_only_files} cloud-only` }}
      </div>
    </div>
  </div>
</template>
