import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";

const dist = process.argv[2] ?? "dist";
const manifest = JSON.parse(readFileSync(join(dist, ".vite", "manifest.json"), "utf8"));
const initial = new Set();
const visited = new Set();

function collectStaticImports(key) {
  if (visited.has(key)) return;
  visited.add(key);
  const chunk = manifest[key];
  if (!chunk) throw new Error(`Missing Vite manifest entry ${key}`);
  initial.add(chunk.file);
  for (const css of chunk.css ?? []) initial.add(css);
  for (const dependency of chunk.imports ?? []) collectStaticImports(dependency);
}

const isCode = (file) => /\.(?:m?js|css)$/.test(file);
const gzipTotal = (files) => files.filter(isCode).reduce((total, file) => (
  total + gzipSync(readFileSync(join(dist, file))).length
), 0);

collectStaticImports("index.html");
const allCode = readdirSync(dist, { recursive: true });
for (const [label, size, limit] of [
  ["Startup JS and CSS", gzipTotal([...initial]), 200],
  ["All JS and CSS", gzipTotal(allCode), 230],
]) {
  console.log(`${label}: ${(size / 1024).toFixed(2)} / ${limit} KiB gzip`);
  if (size > limit * 1024) process.exitCode = 1;
}
