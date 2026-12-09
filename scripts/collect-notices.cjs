const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const windows = "x86_64-pc-windows-msvc";
const noticeName = /^(licen[cs]es?|copying|copyright|notices?|unlicense)(?:[._-]|$)/i;
const releaseLicenses = new Map([
  ["alloc-stdlib@0.3.0", "alloc-stdlib-BSD-3-Clause.txt"],
  ["selectors@0.41.0", "selectors-MPL-2.0.txt"],
  ["webview2-com@0.39.1", "webview2-rs-MIT.txt"],
  ["webview2-com-sys@0.39.1", "webview2-rs-MIT.txt"],
  ["webview2-com-macros@0.8.1", "webview2-rs-MIT.txt"],
]);

function run(executable, args) {
  return execFileSync(executable, args, { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
}

function noticeFiles(directory) {
  const files = [];
  for (const item of fs.readdirSync(directory, { withFileTypes: true })) {
    if (!noticeName.test(item.name)) continue;
    if (item.isFile()) files.push(item.name);
    else if (item.isDirectory()) {
      for (const name of fs.readdirSync(path.join(directory, item.name))) {
        if (fs.statSync(path.join(directory, item.name, name)).isFile()) files.push(path.join(item.name, name));
      }
    }
  }
  return files.sort();
}

function rustNotice(pkg) {
  const directory = path.dirname(pkg.manifest_path);
  const files = new Set(noticeFiles(directory));
  if (pkg.license_file) files.add(pkg.license_file);
  const contents = Array.from(files, name => `${name}\n${fs.readFileSync(path.join(directory, name), "utf8").trim()}`);
  const vcsFile = path.join(directory, ".cargo_vcs_info.json");
  const sha = fs.existsSync(vcsFile) ? JSON.parse(fs.readFileSync(vcsFile, "utf8")).git?.sha1 : null;
  const repository = /^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/?$/.exec(pkg.repository || "");
  const slug = repository?.[1].replace(/\.git$/u, "");
  const source = slug && sha ? `https://github.com/${slug}/tree/${sha}` : pkg.repository;
  const bundledNotice = releaseLicenses.get(`${pkg.name}@${pkg.version}`);
  if (!contents.length && bundledNotice) {
    contents.push(fs.readFileSync(path.join(__dirname, "release-licenses", bundledNotice), "utf8").trim());
  }
  if (!contents.length) throw new Error(`License text is missing for ${pkg.name}@${pkg.version}`);
  if (pkg.name === "libsqlite3-sys") {
    contents.push("SQLite (bundled)\nhttps://www.sqlite.org/copyright.html\nThe SQLite source code is in the public domain.");
  }
  return { name: pkg.name, version: pkg.version, license: pkg.license, source, contents };
}

function npmNotices() {
  const [project] = JSON.parse(run("cmd.exe", ["/d", "/c", "pnpm list --prod --depth 100 --json"]));
  const packages = new Map();
  function visit(dependencies) {
    for (const [name, dep] of Object.entries(dependencies ?? {})) {
      if (!dep.path || packages.has(`${name}@${dep.version}`)) continue;
      const manifest = JSON.parse(fs.readFileSync(path.join(dep.path, "package.json"), "utf8"));
      const files = noticeFiles(dep.path);
      if (!files.length) throw new Error(`License text is missing for ${name}@${dep.version}`);
      packages.set(`${name}@${dep.version}`, {
        name, version: dep.version, license: manifest.license,
        source: manifest.repository?.url ?? manifest.repository,
        contents: files.map(file => `${file}\n${fs.readFileSync(path.join(dep.path, file), "utf8").trim()}`),
      });
      visit(dep.dependencies);
    }
  }
  visit(project.dependencies);
  const tailwindPath = require.resolve("tailwindcss/package.json");
  const tailwind = JSON.parse(fs.readFileSync(tailwindPath, "utf8"));
  visit({ tailwindcss: { path: path.dirname(tailwindPath), version: tailwind.version } });
  return Array.from(packages.values());
}

function main() {
  const flags = ["-p", "cleandisk-cli", "-p", "cleandisk-gui", "--features", "tauri/custom-protocol"];
  const tree = run("cargo", ["tree", "--locked", "--target", windows, "-e", "normal", "--format", "{p}", "--prefix", "none", ...flags]);
  const ids = new Set(tree.split(/\r?\n/).filter(Boolean).map(line => line.split(" ").slice(0, 2).join(" ")));
  const { packages } = JSON.parse(run("cargo", ["metadata", "--locked", "--format-version=1", "--filter-platform", windows]));
  const rustPackages = packages.filter(pkg => pkg.source && ids.has(`${pkg.name} v${pkg.version}`));
  const notices = [...rustPackages.map(rustNotice), ...npmNotices()];
  notices.sort((a, b) => `${a.name}@${a.version}`.localeCompare(`${b.name}@${b.version}`, "en"));
  const content = notices.map(pkg => [
    `${pkg.name} ${pkg.version} (${pkg.license ?? "see license"})`, pkg.source ?? "", ...pkg.contents,
  ].filter(Boolean).join("\n\n")).join("\n\n" + "-".repeat(72) + "\n\n");
  fs.writeFileSync("target/release/THIRD_PARTY_NOTICES.txt", `CleanDisk Windows x64 third-party notices\n\n${content}\n`, "utf8");
  console.log(`Collected notices for ${notices.length} packages.`);
}

try {
  main();
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
