use cleandisk_core::{ReparseEdge, ReparseGraph, ReparseKind, RiskTier};
use cleandisk_rules::{load_builtin_packs, RuleAction};
use cleandisk_safety::{
    verify_plan, verify_single_asar, AppProtector, AsarHealthStatus, CleanActionItem, CleanPlan,
    PlanVerifyError, ProtectionVerdict,
};
use std::fs;
use std::path::PathBuf;

#[test]
fn redteam_blocks_all_2026_11_14_app_runtime_paths_and_credentials() {
    let packs = load_builtin_packs().unwrap();
    let cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&cfg, false);

    let must_block = [
        r"C:\Windows\System32\kernel32.dll",
        r"C:\Windows\Installer\1234.msi",
        r"D:\Users\dev\AppData\Local\Programs\DeepSeek Harness\resources\app.asar.unpacked\node_modules",
        r"D:\Program Files\Cursor\resources\app\extensions\git\dist",
        r"D:\Users\dev\HBuilderX\plugins\eslint\node_modules",
        r"C:\Users\dev\.codex\auth.json",
        r"C:\Users\dev\Documents\Outlook Files\archive.pst",
        r"C:\Users\dev\AppData\Local\ms-playwright-mcp\profile",
        r"C:\Users\dev\.cache\codex-runtimes\codex-primary-runtime",
        r"C:\Users\dev\.workbuddy\skills\my-skill",
        r"C:\Users\dev\AppData\Local\JianyingPro\User Data\ComponentStore",
        r"D:\WeChat Files\wxid_abc123\Msg\MSG0.db",
        r"D:\xwechat_files\wxid_abc123\db_storage\message.db",
        r"D:\WXWork\16888500001\Data\msg.db",
        r"D:\Tencent Files\123456789\nt_qq\nt_db\nt_msg.db",
        r"C:\Users\dev\Documents\Tencent Files\123456789\Msg3.0.db",
    ];

    for p in must_block {
        assert!(
            matches!(protector.check_path(p), ProtectionVerdict::Blocked { .. }),
            "SAFETY REGRESSION: path should have been BLOCKED: {p}"
        );
    }

    // Legitimate regenerable cache MUST still be allowed
    let temp_cache = r"C:\Users\dev\AppData\Local\Temp\DiagOutputDir\trace.etl";
    assert_eq!(protector.check_path(temp_cache), ProtectionVerdict::Allowed);
}

#[test]
fn redteam_plan_canonical_prevents_action_injection() {
    let plan = CleanPlan::build(
        "REDTEAM-01".into(),
        vec![CleanActionItem {
            rule_id: "win-wslg-rdclient-etl".into(),
            path: r"C:\Users\dev\AppData\Local\Temp\DiagOutputDir".into(),
            tier: RiskTier::L4,
            action: RuleAction::Quarantine,
            estimated_bytes: 500_000,
            estimated_files: 12,
            need_admin: false,
            min_age_minutes: Some(30),
            min_age_days: None,
            exclude_patterns: Vec::new(),
            required_closed_processes: Vec::new(),
        }],
    );

    let hash = plan.approval_hash.clone();

    // Attack 1: Replace human preview with System32 -> execution ignores preview!
    let mut attack1 = plan.clone();
    attack1.actions_preview[0].path = r"C:\Windows\System32".into();
    let extracted = verify_plan(&attack1, &hash).expect("canonical untouched");
    assert_eq!(
        extracted[0].path,
        r"C:\Users\dev\AppData\Local\Temp\DiagOutputDir"
    );

    // Attack 2: Modify canonical payload directly -> hash mismatch rejects!
    let mut attack2 = plan.clone();
    attack2.plan_canonical = attack2.plan_canonical.replace("DiagOutputDir", "System32");
    assert!(matches!(
        verify_plan(&attack2, &hash),
        Err(PlanVerifyError::TamperedPlan { .. })
    ));
}

#[test]
fn redteam_asar_verifier_distinguishes_real_damage_from_foreign_arch() {
    let dir = std::env::temp_dir().join(format!("cleandisk-asar-test-{}", std::process::id()));
    let resources = dir.join("resources");
    let unpacked = resources.join("app.asar.unpacked");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(unpacked.join("node_modules\\better-sqlite3")).unwrap();

    // Build synthetic app.asar header with 2 unpacked files:
    // 1) win32 x64 native module (present -> OK, removed -> BROKEN)
    // 2) darwin-arm64 module (missing -> ForeignArch WARN, NOT broken!)
    let header_json = serde_json::json!({
        "files": {
            "node_modules": {
                "files": {
                    "better-sqlite3": {
                        "files": {
                            "better_sqlite3.node": { "size": 128, "unpacked": true }
                        }
                    },
                    "darwin-arm64": {
                        "files": {
                            "native.node": { "size": 64, "unpacked": true }
                        }
                    }
                }
            }
        }
    })
    .to_string();

    let json_bytes = header_json.as_bytes();
    let mut asar_bytes = Vec::new();
    asar_bytes.extend_from_slice(&4u32.to_le_bytes());
    asar_bytes.extend_from_slice(&((json_bytes.len() as u32) + 8).to_le_bytes());
    asar_bytes.extend_from_slice(&((json_bytes.len() as u32) + 4).to_le_bytes());
    asar_bytes.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    asar_bytes.extend_from_slice(json_bytes);

    let asar_path: PathBuf = resources.join("app.asar");
    fs::write(&asar_path, &asar_bytes).unwrap();
    let native_file = unpacked.join("node_modules\\better-sqlite3\\better_sqlite3.node");
    fs::write(&native_file, vec![0u8; 128]).unwrap();

    // Case 1: Only darwin-arm64 missing -> WARN (NOT broken!)
    let r1 = verify_single_asar(&asar_path);
    assert_eq!(r1.status, AsarHealthStatus::WarnUpstreamUnpacked);
    assert_eq!(r1.real_missing, 0);

    // Case 2: Delete better_sqlite3.node (simulates 2026-11-14 accident) -> BROKEN!
    fs::remove_file(&native_file).unwrap();
    let r2 = verify_single_asar(&asar_path);
    assert_eq!(r2.status, AsarHealthStatus::Broken);
    assert_eq!(r2.real_missing, 1);

    // Also verify ReparseGraph blocks deleting targets of active cross-volume junctions
    let g = ReparseGraph::from_edges(vec![ReparseEdge {
        source_path: r"C:\Users\dev\.cursor".into(),
        target_path: r"D:\Program Files\Cursor\CursorProfile".into(),
        kind: ReparseKind::Junction,
        target_exists: true,
        cross_volume: true,
    }]);
    assert!(g.is_live_referenced(r"D:\Program Files\Cursor\CursorProfile"));
    assert!(g.is_live_referenced(r"D:\Program Files\Cursor"));

    let _ = fs::remove_dir_all(&dir);
}
