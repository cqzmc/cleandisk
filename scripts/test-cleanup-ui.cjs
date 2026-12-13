const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { chromium } = require(process.env.CLEANDISK_PLAYWRIGHT_MODULE || "playwright");

const assetRoot = path.resolve(process.argv[2] ?? "dist");
const url = "http://cleandisk.test/";

async function run() {
  const browser = await chromium.launch({
    headless: true,
    channel: process.env.CLEANDISK_BROWSER_CHANNEL || undefined,
  });
  try {
    const page = await browser.newPage({ viewport: { width: 1100, height: 750 } });
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/*", async (route) => {
      const request = new URL(route.request().url());
      if (request.origin !== new URL(url).origin) return route.abort();
      const file = path.resolve(assetRoot, "." + request.pathname.replace(/^\/$/, "/index.html"));
      if (!file.startsWith(assetRoot + path.sep) || !fs.existsSync(file)) return route.abort();
      return route.fulfill({ path: file });
    });
    await page.addInitScript(() => {
      const GiB = 1024 ** 3;
      const kept = "C:\\Demo\\Keep";
      const disposable = "C:\\Demo\\Cache";
      const downloadable = "C:\\Dev\\Cache";
      const browserCache = "C:\\Browser\\Profile 2\\Cache";
      const candidates = [
        { rule_id: "fixture-cache", name_zh: "测试推荐缓存", recommended: true,
          matched_paths: [kept, disposable], matched_path_sizes: [7 * GiB, 5 * GiB], eligible_bytes: 12 * GiB },
        { rule_id: "fixture-dev", name_zh: "测试依赖缓存", recommended: false, rebuild_cost: "redownload",
          matched_paths: [downloadable], matched_path_sizes: [GiB], eligible_bytes: GiB },
        { rule_id: "chrome-browser-cache", name_zh: "测试浏览器缓存", recommended: false, category: "browser_cache",
          matched_paths: [browserCache], matched_path_sizes: [GiB], eligible_bytes: GiB },
      ].map((item) => ({
        tier: "L4", action: "quarantine", category: "system_temp", opt_in_only: false, eligible_files: 4,
        name_en: item.rule_id, description_zh: "合成测试数据", required_closed_processes: [], exclude_patterns: [], ...item,
      }));
      const baseline = { filesystem: "NTFS", drive_type: "Fixed", total_bytes: 200 * GiB };
      const volumes = [
        { ...baseline, root: "C:\\", label: "Windows", free_bytes: 3 * GiB, used_bytes: 197 * GiB, free_percent: 1.5, is_system_drive: true },
        { ...baseline, root: "D:\\", label: "Data", free_bytes: 100 * GiB, used_bytes: 100 * GiB, free_percent: 50 },
      ];
      window.commands = [];
      window.maintenance = { state: "ExternalTask", enabled: true, legacy_can_pause: true, recent_runs: [] };
      localStorage.setItem("cleandisk.locale", "zh");
      localStorage.setItem("cleandisk.update.autoCheck", "false");
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
      window.__TAURI_INTERNALS__ = {
        transformCallback() { return 1; },
        unregisterCallback() {},
        async invoke(name, args = {}) {
          window.commands.push({ name, args });
          switch (name) {
            case "get_system_overview":
              return { volumes, is_elevated: false };
            case "inspect_installed_app_storage":
              return [
                { name: "Windows Software Development Kit - Windows 10.0.18362.1", version: "10.1.18362.1", install_path: "C:\\ProgramData\\Package Cache\\{126dedf0-cc0e-4b48-9ece-806b0e437195}", reported_bytes: 2 * GiB },
                { name: "Unmeasured app", version: "1.0", install_path: "D:\\Apps\\Unmeasured", reported_bytes: null },
                { name: "Unknown size", version: null, install_path: null, reported_bytes: null },
              ];
            case "list_wsl_vhdx_disks":
              return [
                { id: "docker-desktop-data", label: "Docker Desktop", kind: "docker", vhdx_path: "C:\\Users\\Demo\\AppData\\Local\\Docker\\wsl\\disk\\docker_data.vhdx", apparent_bytes: 40 * GiB, ondisk_bytes: 18 * GiB, is_sparse: true, is_running: false, state_code: null },
              ];
            case "measure_registered_app_location":
              return 3 * GiB;
            case "inspect_custom_cache_locations":
              return args.portableProfile
                ? [{ app: "Firefox", path: "D:\\Portable\\cache2\\entries", logical_bytes: 16 * 1024 }]
                : [{ app: "Cargo", path: "D:\\Cache\\registry\\cache", logical_bytes: null }];
            case "inspect_docker_usage":
              if (window.dockerUnavailable) throw new Error("docker_not_found");
              return [
                { category: "Images", size: "2.5GB", count: "3", active: "2" },
                { category: "Local Volumes", size: "7GB", count: "2", active: "1" },
                { category: "Build Cache", size: "12GB", count: "8", active: "1" },
              ];
            case "import_retained_paths":
              return [];
            case "set_retained_path":
              return args.retain ? [args.path] : [];
            case "get_guard_status":
              return structuredClone(window.maintenance);
            case "export_and_pause_legacy_guard":
              window.maintenance = { state: "NotInstalled", enabled: false, legacy_paused: true, recent_runs: [] };
              return "C:\Test\legacy.xml";
            case "install_guard_schedule":
              window.maintenance = { ...window.maintenance, state: "Managed", enabled: true,
                low_space_only: args.lowSpaceOnly, automatic_isolation: args.automaticIsolation };
              return "scheduled";
            case "uninstall_guard_schedule":
              window.maintenance = { ...window.maintenance, state: "NotInstalled", enabled: false };
              return "off";
            case "preview_maintenance_isolation":
              window.maintenance.recent_runs.push({
                isolation_preview: true, ran_at: new Date().toISOString(),
                total_quarantined_files: 2, total_quarantined_bytes: 8 * 1024,
              });
              return null;
            case "evaluate_cleanup_plan":
              return {
                summary: {
                  candidates: args.refreshRuleIds?.length ? [] : args.quickOnly
                    ? candidates.filter((candidate) => candidate.rule_id !== "fixture-dev") : candidates,
                },
                plan: { actions_preview: [] },
              };
            case "build_custom_plan": {
              const actions = args.request.selected_candidates.flatMap((candidate) =>
                candidate.matched_paths.map((file, index) => ({
                  rule_id: candidate.rule_id, path: file, estimated_bytes: candidate.matched_path_sizes[index],
                }))
              );
              return {
                approval_hash: "fixture-plan", actions_preview: actions,
                total_bytes: actions.reduce((total, action) => total + action.estimated_bytes, 0),
              };
            }
            case "execute_cleanup_plan": {
              const request = args.request;
              const base = { track_mode: request.track_mode, rollback_recommended: false,
                total_skipped_items: 0, details: [], skipped_reasons: [] };
              if (request.dry_run) {
                return { ...base, dry_run: true, preflight_token: "fixture-preflight",
                  total_moved_items: 1, total_bytes_processed: 5 * GiB };
              }
              if (request.expected_preflight !== "fixture-preflight") throw new Error("Missing preflight");
              if (window.exerciseVerifiedMove) {
                return { ...base, dry_run: false, total_moved_items: 1, total_bytes_processed: 5 * GiB,
                  details: [{ path: disposable, status: "recycled", moved_items: 1, skipped_items: 0 }] };
              }
              return { ...base, dry_run: false, total_moved_items: 0, total_bytes_processed: 0,
                total_unverified_items: 1, volume_space: [{ root: "C:", before: 3 * GiB, after: 3 * GiB }] };
            }
            case "plugin:event|listen":
              return window.commands.length;
            default:
              return null;
          }
        },
      };
    });

    await page.goto(url);
    const button = (name, context = page) => context.getByRole("button", { name, exact: true });
    await button("快速检查").waitFor();
    await button("完整检查").waitFor();
    await button("应用占用").waitFor();
    await button("定时检查").waitFor();
    await button("手机存储").waitFor();
    await button("系统信息").waitFor();
    assert.equal(await button("更多工具").count(), 0);
    await page.waitForFunction(() => window.commands.some(({ name }) => name === "get_system_overview"));
    assert(!(await page.evaluate(() => window.commands.some(({ name }) => name === "evaluate_cleanup_plan"))));
    const startup = await page.evaluate(() => ({
      readyMs: performance.now(),
      assets: performance.getEntriesByType("resource").map(({ name }) => new URL(name).pathname),
    }));
    assert(!startup.assets.some((asset) => /\/(?:AndroidStoragePanel|AndroidBackups|SpaceDetails)-/.test(asset)));
    console.log(`Quick-check entry visible in ${Math.round(startup.readyMs)} ms (mocked browser smoke run).`);

    await button("快速检查").click();
    await page.getByText("原盘即时释放 0 B", { exact: true }).waitFor();
    await page.getByRole("button", { name: /测试浏览器缓存/ }).click();
    assert(!(await page.getByRole("checkbox", { name: "处理 C:\\Browser\\Profile 2\\Cache", exact: true }).isChecked()));
    assert.equal(await page.getByRole("button", { name: /测试依赖缓存/ }).count(), 0);
    await button("完整检查").click();
    await page.getByRole("button", { name: /测试依赖缓存/ }).click();
    assert(!(await page.getByRole("checkbox", { name: "处理 C:\\Dev\\Cache", exact: true }).isChecked()));

    await page.getByRole("button", { name: /测试推荐缓存/ }).click();
    const retained = page.getByRole("checkbox", { name: "处理 C:\\Demo\\Keep", exact: true });
    assert(await retained.isChecked());
    await button("始终保留 C:\\Demo\\Keep").click();
    await page.waitForFunction(() => window.commands.some(({ name }) => name === "set_retained_path"));
    assert(await retained.isDisabled());

    await button("预览方案").click();
    const approval = page.getByRole("dialog", { name: "确认清理方案" });
    await approval.waitFor();
    assert.match(await approval.locator(".cd-space-summary").innerText(), /原盘即时释放\s+0 B/);
    assert.equal(await approval.getByText("C:\\Demo\\Keep", { exact: true }).count(), 0);
    await button("移入回收站", approval).click();
    await page.getByText("部分结果待核对", { exact: true }).waitFor();
    await page.getByText("可用空间变化", { exact: true }).waitFor();
    await button("完成").click();

    await page.evaluate(() => { window.exerciseVerifiedMove = true; });
    await button("预览方案").click();
    await button("移入回收站", approval).click();
    await page.waitForFunction(() => window.commands.some(({ name, args }) =>
      name === "evaluate_cleanup_plan" && args.refreshRuleIds?.includes("fixture-cache")));
    await button("完成").click();
    await page.getByRole("button", { name: /测试依赖缓存/ }).waitFor();
    assert.equal(await page.getByRole("button", { name: /测试推荐缓存/ }).count(), 0);

    await button("应用占用").click();
    const usage = page.getByRole("dialog", { name: "应用占用" });
    await usage.getByText("Windows Software Development Kit - Windows 10.0.18362.1", { exact: true }).waitFor();
    const usageBox = await usage.boundingBox();
    assert(usageBox && Math.round(usageBox.width) === 460, `Expected 460px drawer width, got ${usageBox?.width}`);
    const overflow = await usage.locator(".cd-drawer-body").evaluate((el) => ({
      scrollWidth: el.scrollWidth,
      clientWidth: el.clientWidth,
    }));
    assert(overflow.scrollWidth <= overflow.clientWidth + 1, `Drawer overflowed horizontally: ${JSON.stringify(overflow)}`);
    await usage.getByText("未登记", { exact: true }).waitFor();
    await button("测算", usage).click();
    await usage.getByText("3.0 GB", { exact: true }).waitFor();
    await usage.getByText("构建缓存", { exact: true }).waitFor();
    await usage.getByText("本地数据卷", { exact: true }).waitFor();
    await usage.getByText("Docker Desktop", { exact: true }).waitFor();
    assert.equal(await usage.getByText("12GB", { exact: true }).count(), 1);
    await page.evaluate(() => { window.dockerUnavailable = true; });
    await button("刷新 Docker 占用", usage).click();
    await usage.getByText(/未检测到 Docker Desktop/).waitFor();
    await page.evaluate(() => { window.dockerUnavailable = false; });
    await button("刷新 Docker 占用", usage).click();
    await usage.getByText("构建缓存", { exact: true }).waitFor();
    await usage.getByText("待核对", { exact: true }).waitFor();
    await button("手动检测", usage).click();
    await usage.getByRole("textbox", { name: "便携浏览器配置目录" }).fill("D:\\Portable");
    await button("检查", usage).click();
    await usage.getByText("Firefox", { exact: true }).waitFor();
    await usage.getByRole("searchbox", { name: "搜索已安装应用" }).fill("Unknown");
    assert.equal(await usage.getByText("Windows Software Development Kit - Windows 10.0.18362.1", { exact: true }).count(), 0);
    await button("关闭", usage).click();

    await button("专项清理").click();
    await page.getByText("Docker Desktop", { exact: true }).waitFor();
    assert.equal(await button("附件去重").count(), 0);
    assert.equal(await button("压缩管理").count(), 0);
    await button("智能清理").click();

    await button("定时检查").click();
    await page.getByText(/存在遗留计划任务/).waitFor();
    assert.equal(await button("开启计划").count(), 0);
    await button("备份并停用").click();
    const migration = page.getByRole("dialog", { name: "备份并停用遗留任务" });
    await migration.waitFor();
    assert(!(await page.evaluate(() => window.commands.some(x => x.name === "export_and_pause_legacy_guard"))));
    await button("确认停用", migration).click();
    await page.getByText(/旧任务已备份至/).waitFor();
    await page.getByLabel("检查频率").selectOption("0");
    await button("开启计划").click();
    await page.getByText("低空间触发", { exact: true }).waitFor();
    await button("关闭计划").click();
    await page.getByLabel("检查频率").selectOption("168");
    await page.getByRole("checkbox", { name: "启用 ETL 日志自动隔离" }).check();
    assert(await button("启用自动隔离").isDisabled());
    await button("预演隔离").click();
    await button("启用自动隔离").click();
    await page.getByText("ETL 自动隔离", { exact: true }).waitFor();
    const commands = await page.evaluate(() => window.commands);
    assert.deepEqual(commands.filter(({ name }) => name === "evaluate_cleanup_plan").slice(0, 2)
      .map(({ args }) => args.quickOnly), [true, false]);
    assert.deepEqual(commands.filter(({ name }) => name === "execute_cleanup_plan")
      .map(({ args }) => args.request.expected_preflight), [null, "fixture-preflight", null, "fixture-preflight"]);
    assert.deepEqual(commands.filter(({ name }) => name === "install_guard_schedule")
      .map(({ args }) => [args.intervalHours, args.lowSpaceOnly, args.automaticIsolation]),
      [[24, true, false], [168, false, true]]);
    assert.deepEqual(errors, []);
    console.log("Cleanup UI passed scans, retained paths, preflight, receipts, targeted refresh, storage details and task checks.");
  } finally {
    await browser.close();
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
