<script setup lang="ts">
import { computed } from "vue";

type RectSpec = readonly [number, number, number, number, number];
type CircleSpec = readonly [number, number, number, 1?];
type IconSpec = string | readonly [string, (readonly RectSpec[] | undefined)?, (readonly CircleSpec[] | undefined)?];

const ICONS = {
  target: ["M19.2 10a8 8 0 1 1-5.2-5.2M15.7 12a3.7 3.7 0 1 1-3.7-3.7|m20 4-8 8m.6-4.8L12 12l4.8-.6", , [[12, 12, 1.15, 1]]],
  disk: ["M3 14h18|M13 17h4", [[3, 4, 18, 16, 3]], [[8, 17, 1, 1]]],
  "hard-drive": ["M3 12.5 6.2 6a2 2 0 0 1 1.8-1.1h8A2 2 0 0 1 17.8 6l3.2 6.5|M6.5 15.25h.1m3.6 0h.1", [[3, 12, 18, 6.5, 1.8]]],
  "pie-chart": ["M12 3v9h9", , [[12, 12, 9]]],
  "chart-bar": "M3 3v16a2 2 0 0 0 2 2h16|M18 17V9|M13 17V5|M8 17v-3",
  broom: "m13 10 5.6-6a1.5 1.5 0 0 1 2.2 2l-5.6 6M11.5 9l4.7 4.5-5.5 7.1a1.2 1.2 0 0 1-1.7.2l-5.8-4.3a1.2 1.2 0 0 1 0-1.9Z|m7.1 12.3 6.3 5M7 19l2.8-3.5",
  history: "M3 12a9 9 0 1 1 2.6 6.4M3 8v4h4m5-6v6l3 2",
  "archive-restore": ["M4.5 8v10a2 2 0 0 0 2 2h2|M19.5 8v10a2 2 0 0 1-2 2h-2|m9 15 3-3 3 3|M12 12v8.5", [[2.5, 3.5, 19, 4.5, 1.2]]],
  layout: ["", [[3, 3, 7, 9, 1.5], [14, 3, 7, 5, 1.5], [14, 12, 7, 9, 1.5], [3, 16, 7, 5, 1.5]]],
  layers: "M12 3 3 8l9 5 9-5-9-5Z|m3 13 9 5 9-5|m3 18 9 5 9-5",
  sparkles: "M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9L12 3Z|M19 16l.8 2.2L22 19l-2.2.8L19 22l-.8-2.2L16 19l2.2-.8L19 16Z",
  robot: ["M12 2.5v3|M1.5 13h2|M20.5 13h2|M9.2 16.5c.85.65 1.8 1 2.8 1s1.95-.35 2.8-1", [[3.5, 5.5, 17, 15.5, 3.8]], [[9, 12, 1.3, 1], [15, 12, 1.3, 1]]],
  move: "M5 9h14l-4-4|M19 15H5l4 4",
  settings: ["M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 .92-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51.92H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z", , [[12, 12, 3]]],
  archive: ["M5 8v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8|M10 12h4", [[3, 4, 18, 4, 1]]],
  trash: "M3 6h18|M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2|M6 6l1 14a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-14",
  shield: "M12 3l7 3v5c0 5-3.1 8.6-7 10-3.9-1.4-7-5-7-10V6l7-3Z|m9 12 2 2 4-4",
  cloud: "M17.5 19H7a4.5 4.5 0 0 1-.4-9A6 6 0 0 1 18.2 11a3.5 3.5 0 0 1-.7 8Z",
  windows: ["", [[3, 3, 8, 8, 1], [13, 3, 8, 8, 1], [3, 13, 8, 8, 1], [13, 13, 8, 8, 1]]],
  clock: ["M12 7v5l3 2", , [[12, 12, 9]]],
  book: "M4 5.5A2.5 2.5 0 0 1 6.5 3H20v18H6.5A2.5 2.5 0 0 1 4 18.5v-13Z|M4 18.5A2.5 2.5 0 0 1 6.5 16H20",
  sun: ["M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41", , [[12, 12, 4]]],
  moon: "M21 12.8A8.5 8.5 0 1 1 11.2 3a6.5 6.5 0 0 0 9.8 9.8Z",
  globe: ["M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18", , [[12, 12, 9]]],
  code: "m8 9-4 3 4 3|m16 9 4 3-4 3|m13.5 6-3 12",
  briefcase: ["M8 7V5a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2", [[3, 7, 18, 13, 2]]],
  search: ["m20 20-3.5-3.5", , [[11, 11, 7]]],
  "arrow-left": "M19 12H5|m11 6-6 6 6 6",
  "arrow-up": "M12 19V5|m6 11 6-6 6 6",
  sliders: "M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3|M2 14h4M10 8h4M18 16h4",
  "chevron-left": "m15 18-6-6 6-6",
  "chevron-right": "m9 6 6 6-6 6",
  "chevron-down": "m6 9 6 6 6-6",
  calendar: ["M16 2.5v4M8 2.5v4M3 9.5h18", [[3, 4.5, 18, 16.5, 2.5]]],
  sidebar: ["M9 4v16", [[3, 4, 18, 16, 2]]],
  refresh: "M20 11a8 8 0 0 0-14.5-4.6L3 9|M3 4v5h5|M4 13a8 8 0 0 0 14.5 4.6L21 15|M21 20v-5h-5",
  download: "M12 3v12|m7 10 5 5 5-5|M5 20h14",
  check: "m5 12 4.5 4.5L19 7",
  alert: "M12 9v4|M12 17h.01|M10.3 3.9 2.2 18a2 2 0 0 0 1.7 3h16.2a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z",
  x: "M18 6 6 18M6 6l12 12",
  image: ["m3 17 5-5 4 4 4-5 5 6", [[3, 3, 18, 18, 3]], [[9, 9, 1.5]]],
  play: "m8 5 11 7-11 7V5Z",
  folder: "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z",
  link: "M10 13a5 5 0 0 0 7.1 0l2.8-2.8a5 5 0 0 0-7.1-7.1L11.2 4.7|M14 11a5 5 0 0 0-7.1 0L4.1 13.8a5 5 0 0 0 7.1 7.1l1.6-1.6",
  copy: ["M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1", [[9, 9, 12, 12, 2]]],
  zap: "M13 2 4 14h7l-1 8 10-12h-7l0-8Z",
  gauge: "M12 14l4-4|M3.34 19a10 10 0 1 1 17.32 0",
  lock: ["M8 11V7a4 4 0 0 1 8 0v4", [[4, 11, 16, 10, 2]]],
  cpu: ["M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4", [[6, 6, 12, 12, 2], [9.5, 9.5, 5, 5, 0.8]]],
  memory: ["M7 11v2M11 11v2M15 11v2M7 17v2M12 17v2M17 17v2", [[3, 7, 18, 10, 2]]],
  monitor: ["M8 20h8M12 16v4", [[3, 4, 18, 12, 2]]],
  board: ["M15 8h2M15 12h2M7 16h10", [[3, 3, 18, 18, 2.5], [7, 7, 5, 5, 1]]],
  battery: ["M21 10v4|M7 11h6", [[3, 7, 16, 10, 2]]],
  clipboard: ["M9 4V3a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v1", [[6, 4, 12, 16, 2]]],
  wifi: ["M5 12.6a10 10 0 0 1 14 0|M8.5 16.1a5 5 0 0 1 7 0|M2 8.8a15 15 0 0 1 20 0", , [[12, 19.5, 1, 1]]],
  phone: ["M11 18h2", [[6, 2, 12, 20, 2]]],
  eye: ["M2 12s3.8-6.5 10-6.5S22 12 22 12s-3.8 6.5-10 6.5S2 12 2 12Z", , [[12, 12, 2.8]]],
  "eye-off": "M3 3l18 18|M10.6 10.6a2.8 2.8 0 0 0 3.8 3.8|M9.9 5.2A10.7 10.7 0 0 1 12 5c6.2 0 10 7 10 7a17 17 0 0 1-3.6 4.4|M6.6 6.6C3.9 8.5 2 12 2 12s3.8 6.5 10 6.5c1.5 0 2.9-.3 4.1-.9",
  more: ["", , [[6, 12, 1.3, 1], [12, 12, 1.3, 1], [18, 12, 1.3, 1]]],
  info: ["M12 16v-4", , [[12, 12, 9], [12, 8.2, 0.9, 1]]],
  "external-link": "M14 5h5v5|M10 14 19 5|M19 13v5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h5",
  github: "M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.08-1.25-.27-2.48-1-3.5.28-1.15.28-2.35 0-3.5 0 0-1 0-3 1.5-2.64-.5-5.36-.5-8 0C6 2 5 2 5 2c-.3 1.15-.3 2.35 0 3.5A5.4 5.4 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.39.49-.68 1.05-.85 1.65-.17.6-.22 1.23-.15 1.85v4|M9 18c-4.51 2-5-2-7-2",
} as const satisfies Record<string, IconSpec>;

export type IconName = keyof typeof ICONS;

const props = withDefaults(
  defineProps<{
    name: IconName;
    size?: number;
  }>(),
  { size: 16 }
);

const shape = computed(() => {
  const spec = ICONS[props.name] as IconSpec | undefined;
  if (!spec) return { paths: [] as string[], rects: [] as readonly RectSpec[], circles: [] as readonly CircleSpec[] };
  const raw = typeof spec === "string" ? spec : spec[0];
  return {
    paths: raw ? raw.split("|") : [],
    rects: typeof spec === "string" ? [] : (spec[1] ?? []),
    circles: typeof spec === "string" ? [] : (spec[2] ?? []),
  };
});
</script>

<template>
  <svg
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.7"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    class="shrink-0"
  >
    <rect v-for="(r, i) in shape.rects" :key="'r' + i" :x="r[0]" :y="r[1]" :width="r[2]" :height="r[3]" :rx="r[4]" />
    <path v-for="(d, i) in shape.paths" :key="'p' + i" :d="d" />
    <circle
      v-for="(c, i) in shape.circles"
      :key="'c' + i"
      :cx="c[0]"
      :cy="c[1]"
      :r="c[2]"
      :fill="c[3] ? 'currentColor' : undefined"
      :stroke="c[3] ? 'none' : undefined"
    />
  </svg>
</template>
