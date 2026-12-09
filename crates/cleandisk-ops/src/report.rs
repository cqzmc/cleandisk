use crate::accounts::AccountsAuditReport;
use cleandisk_core::{ScanSnapshot, SnapshotDiff};
use cleandisk_rules::EvaluationSummary;
use cleandisk_safety::AsarAppReport;
use std::fmt::Write as _;

/// Generates a clean, self-contained Markdown diagnostic report covering scan accounting,
/// net-growth attribution, cloud placeholder filter, tiered candidates, accounts, and Electron health.
pub fn render_markdown_report(
    snapshot: Option<&ScanSnapshot>,
    diff: Option<&SnapshotDiff>,
    eval: Option<&EvaluationSummary>,
    accounts: Option<&AccountsAuditReport>,
    health: &[AsarAppReport],
) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "# CleanDisk System Storage Diagnostic Report\n");
    let _ = writeln!(
        md,
        "- Generated (UTC): `{}`",
        chrono::Utc::now().to_rfc3339()
    );

    if let Some(snap) = snapshot {
        let _ = writeln!(
            md,
            "- Scanned Root: `{}` ({:.2}s, {} files, {} dirs)\n",
            snap.root_path,
            snap.duration_ms as f64 / 1000.0,
            snap.total_files,
            snap.total_dirs
        );
        if let Some(v) = &snap.volume {
            let _ = writeln!(md, "## 1. Volume Accounting\n");
            let _ = writeln!(md, "| Metric | Value |");
            let _ = writeln!(md, "|---|---:|");
            let _ = writeln!(md, "| Total Capacity | {} |", fmt_b(v.total_bytes));
            let _ = writeln!(md, "| Volume Used | {} |", fmt_b(v.used_bytes));
            let _ = writeln!(
                md,
                "| Volume Free | {} ({:.1}%) |",
                fmt_b(v.free_bytes),
                v.free_percent
            );
            let _ = writeln!(
                md,
                "| Measured Physical On-Disk | {} |",
                fmt_b(snap.accounting.measured_ondisk_bytes)
            );
            let _ = writeln!(
                md,
                "| Measured Logical Apparent | {} |",
                fmt_b(snap.accounting.measured_apparent_bytes)
            );
            let _ = writeln!(
                md,
                "| Cloud-Only Placeholders (0 B Local) | {} |",
                fmt_b(snap.accounting.cloud_only_apparent_bytes)
            );
            let _ = writeln!(
                md,
                "| NTFS Metadata / Inaccessible Gap | {} ({} dirs) |\n",
                fmt_sb(snap.accounting.ntfs_gap_bytes),
                snap.accounting.inaccessible_dirs
            );
        }

        let _ = writeln!(md, "## 2. Top-Level Directories\n");
        let _ = writeln!(md, "| Tier | Path | On-Disk | Apparent | Files |");
        let _ = writeln!(md, "|---|---|---:|---:|---:|");
        for d in snap.dirs.iter().filter(|d| d.depth == 1).take(15) {
            let _ = writeln!(
                md,
                "| `{:?}` | `{}` | {} | {} | {} |",
                d.risk_hint,
                d.path,
                fmt_b(d.ondisk_bytes),
                fmt_b(d.apparent_bytes),
                d.file_count
            );
        }
        let _ = writeln!(md);
    }

    if let Some(d) = diff {
        let _ = writeln!(md, "## 3. Net-Growth Diff\n");
        let _ = writeln!(
            md,
            "- Free Space Change: **{}** | Measured On-Disk Change: **{}**\n",
            fmt_sb(d.free_space_delta_bytes),
            fmt_sb(d.measured_ondisk_delta_bytes)
        );
        if !d.top_growers.is_empty() {
            let _ = writeln!(md, "| Path | Delta |");
            let _ = writeln!(md, "|---|---:|");
            for g in d.top_growers.iter().take(10) {
                let _ = writeln!(md, "| `{}` | +{} |", g.path, fmt_b(g.delta_bytes as u64));
            }
            let _ = writeln!(md);
        }
    }

    if let Some(ev) = eval {
        let _ = writeln!(md, "## 4. Tiered Cleanup Candidates (Read-Only)\n");
        let _ = writeln!(
            md,
            "- **L4 Safe Temp**: {} · **L3 Dev/AI**: {} · **L2 Accounts/Cloud**: {} · **L1 OS-API**: {}\n",
            fmt_b(ev.total_reclaimable_l4_bytes),
            fmt_b(ev.total_reclaimable_l3_bytes),
            fmt_b(ev.total_special_l2_bytes),
            fmt_b(ev.total_os_api_l1_bytes)
        );
        let _ = writeln!(md, "| Tier | Rule | Action | Eligible Size | Files |");
        let _ = writeln!(md, "|---|---|---|---:|---:|");
        for c in &ev.candidates {
            let _ = writeln!(
                md,
                "| `{:?}` | `{}` | `{:?}` | {} | {} |",
                c.tier,
                c.rule_id,
                c.action,
                fmt_b(c.eligible_bytes),
                c.eligible_files
            );
        }
        let _ = writeln!(md);
    }

    if let Some(ac) = accounts {
        let _ = writeln!(md, "## 5. Microsoft 365 & Local Profiles\n");
        let _ = writeln!(
            md,
            "- Outlook Profiles: `{:?}` · WAM Caches: {}",
            ac.outlook_profiles,
            fmt_b(ac.wam_cache_bytes)
        );
        for s in &ac.outlook_stores {
            let _ = writeln!(
                md,
                "- Outlook `{}` ({}): {}",
                s.file_name,
                fmt_b(s.size_bytes),
                s.recommendation_en
            );
        }
        for o in &ac.onedrive_folders {
            let _ = writeln!(
                md,
                "- OneDrive `{}` [{}]: Apparent {}, On-Disk {}, Cloud-Only {} files",
                o.path,
                if o.is_registered_active {
                    "ACTIVE"
                } else {
                    "ORPHAN"
                },
                fmt_b(o.apparent_bytes),
                fmt_b(o.ondisk_bytes),
                o.cloud_only_files
            );
        }
        let _ = writeln!(md);
    }

    if !health.is_empty() {
        let _ = writeln!(md, "## 6. Electron `app.asar.unpacked` Health Check\n");
        let _ = writeln!(
            md,
            "| Status | Present / Expected | Real Missing | App Root |"
        );
        let _ = writeln!(md, "|---|---:|---:|---|");
        for h in health {
            let _ = writeln!(
                md,
                "| `{:?}` | {}/{} | {} | `{}` |",
                h.status, h.present_unpacked, h.expected_unpacked, h.real_missing, h.app_root
            );
        }
    }

    md
}

fn fmt_b(b: u64) -> String {
    const G: f64 = 1024.0 * 1024.0 * 1024.0;
    const M: f64 = 1024.0 * 1024.0;
    const K: f64 = 1024.0;
    let f = b as f64;
    if f >= G {
        format!("{:.2} GiB", f / G)
    } else if f >= M {
        format!("{:.1} MiB", f / M)
    } else if f >= K {
        format!("{:.1} KiB", f / K)
    } else {
        format!("{b} B")
    }
}

fn fmt_sb(b: i64) -> String {
    if b < 0 {
        format!("-{}", fmt_b(b.unsigned_abs()))
    } else {
        format!("+{}", fmt_b(b as u64))
    }
}
