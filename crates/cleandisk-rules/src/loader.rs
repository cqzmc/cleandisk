use crate::schema::{ProtectionConfig, RuleError, RulePack};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn user_rules_dir_path() -> PathBuf {
    cleandisk_core::default_db_path().with_file_name("rules")
}

const BUILTIN_PACKS: &[(&str, &str)] = &[
    (
        "00-protect-builtins.toml",
        include_str!("../../../rules/00-protect-builtins.toml"),
    ),
    (
        "10-windows-system.toml",
        include_str!("../../../rules/10-windows-system.toml"),
    ),
    (
        "20-ms365-accounts.toml",
        include_str!("../../../rules/20-ms365-accounts.toml"),
    ),
    (
        "30-ai-agents.toml",
        include_str!("../../../rules/30-ai-agents.toml"),
    ),
    (
        "40-dev-toolchains.toml",
        include_str!("../../../rules/40-dev-toolchains.toml"),
    ),
    (
        "50-desktop-apps.toml",
        include_str!("../../../rules/50-desktop-apps.toml"),
    ),
    (
        "55-china-office-im.toml",
        include_str!("../../../rules/55-china-office-im.toml"),
    ),
];

pub fn load_builtin_packs() -> Result<Vec<RulePack>, RuleError> {
    static BUILTIN_CACHE: OnceLock<Vec<RulePack>> = OnceLock::new();
    if let Some(cached) = BUILTIN_CACHE.get() {
        return Ok(cached.clone());
    }
    let mut packs = Vec::with_capacity(BUILTIN_PACKS.len());
    for (name, raw) in BUILTIN_PACKS {
        let pack: RulePack = toml::from_str(raw).map_err(|source| RuleError::Parse {
            pack: (*name).to_string(),
            source,
        })?;
        pack.validate()?;
        packs.push(pack);
    }
    let _ = BUILTIN_CACHE.set(packs.clone());
    Ok(packs)
}

pub fn load_all_packs(extra_dir: Option<&Path>) -> Result<Vec<RulePack>, RuleError> {
    let mut packs = load_builtin_packs()?;
    if let Some(dir) = extra_dir {
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)?.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                    let raw = std::fs::read_to_string(&path)?;
                    let pack: RulePack =
                        toml::from_str(&raw).map_err(|source| RuleError::Parse {
                            pack: path.to_string_lossy().to_string(),
                            source,
                        })?;
                    pack.validate()?;
                    if is_builtin_pack(&pack.pack_id) {
                        return Err(RuleError::SafetyInvariant {
                            rule_id: pack.pack_id,
                            reason: "External rule packs cannot use a built-in pack ID".into(),
                        });
                    }
                    packs.push(pack);
                }
            }
        }
    }
    let mut ids = HashSet::new();
    for rule in packs.iter().flat_map(|pack| &pack.rules) {
        if !ids.insert(rule.id.to_ascii_lowercase()) {
            return Err(RuleError::SafetyInvariant {
                rule_id: rule.id.clone(),
                reason: "Rule IDs must be unique across all loaded packs".into(),
            });
        }
    }
    Ok(packs)
}

const BUILTIN_PACK_IDS: &[&str] = &[
    "protect-builtins",
    "windows-system",
    "ms365-accounts",
    "ai-agents",
    "dev-toolchains",
    "desktop-apps",
    "china-office-im",
];

pub(crate) fn is_builtin_pack(pack_id: &str) -> bool {
    BUILTIN_PACK_IDS
        .iter()
        .any(|id| id.eq_ignore_ascii_case(pack_id))
}

pub fn collect_protection_config(packs: &[RulePack]) -> ProtectionConfig {
    use crate::schema::RuleAction;
    use cleandisk_core::RiskTier;

    let mut cfg = ProtectionConfig::default();
    for p in packs {
        cfg.prefixes.extend(p.protect_prefixes.iter().cloned());
        cfg.regexes.extend(p.protect_regexes.iter().cloned());
        cfg.filenames.extend(p.protect_filenames.iter().cloned());
        if is_builtin_pack(&p.pack_id) {
            for rule in &p.rules {
                if matches!(rule.tier, RiskTier::L3 | RiskTier::L4)
                    && matches!(rule.action, RuleAction::Quarantine | RuleAction::RecycleBin)
                {
                    for raw in &rule.paths {
                        if !raw.contains('*') && !raw.contains('?') {
                            cfg.curated_cache_prefixes.push(raw.clone());
                        }
                    }
                }
            }
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_rule_packs_parse_and_pass_safety_invariants() {
        let packs = load_builtin_packs().expect("built-in TOML packs must be valid");
        assert_eq!(packs.len(), 7);
        let total_rules: usize = packs.iter().map(|p| p.rules.len()).sum();
        assert!(total_rules >= 30, "expected rich built-in rule coverage");
    }

    #[test]
    fn rejects_bare_dir_name_rule_without_sibling_marker() {
        let bad_toml = r#"
pack_id = "bad"
version = "1.0.0"
name_en = "Bad"
name_zh = "Bad"

[[rules]]
id = "dangerous-node-modules"
name_en = "Bare node_modules"
name_zh = "裸匹配"
tier = "L3"
category = "dev_toolchain"
action = "quarantine"
rebuild_cost = "redownload"
match_dir_name = "node_modules"
description_en = "bad"
description_zh = "bad"
"#;
        let pack: RulePack = toml::from_str(bad_toml).unwrap();
        let err = pack
            .validate()
            .expect_err("must reject bare match_dir_name");
        assert!(err.to_string().contains("require_sibling_files"));
    }

    #[test]
    fn rejects_hardcoded_user_path() {
        let bad_toml = r#"
pack_id = "bad2"
version = "1.0.0"
name_en = "Bad"
name_zh = "Bad"

[[rules]]
id = "hardcoded-user"
name_en = "Hardcoded"
name_zh = "Hardcoded"
tier = "L4"
category = "system_temp"
action = "quarantine"
rebuild_cost = "instant"
paths = ['C:\Users\alice\AppData\Local\Temp']
description_en = "bad"
description_zh = "bad"
"#;
        let pack: RulePack = toml::from_str(bad_toml).unwrap();
        assert!(pack.validate().is_err());
    }

    #[test]
    fn rejects_guard_eligible_rule_without_explicit_min_age() {
        let bad_toml = r#"
pack_id = "bad-guard"
version = "1.0.0"
name_en = "Bad Guard"
name_zh = "Bad Guard"

[[rules]]
id = "unsafe-guard"
name_en = "Unsafe Guard"
name_zh = "缺少冷却年龄"
tier = "L4"
category = "ai_agent"
action = "quarantine"
rebuild_cost = "instant"
guard_eligible = true
paths = ['%APPDATA%\Code\Cache']
description_en = "bad"
description_zh = "bad"
"#;
        let pack: RulePack = toml::from_str(bad_toml).unwrap();
        let err = pack
            .validate()
            .expect_err("guard_eligible without min_age must fail validation");
        assert!(err.to_string().contains("min_age"));
    }

    #[test]
    fn vscode_ide_caches_is_not_guard_eligible_and_updater_temp_is_split() {
        let packs = load_builtin_packs().unwrap();
        let rules: Vec<_> = packs.iter().flat_map(|p| p.rules.iter()).collect();

        let ide = rules
            .iter()
            .find(|r| r.id == "vscode-ide-caches")
            .expect("vscode-ide-caches missing");
        assert!(!ide.guard_eligible);
        assert!(ide
            .required_closed_processes
            .iter()
            .any(|p| p.eq_ignore_ascii_case("code.exe")));
        assert!(!ide.paths.iter().any(|p| p.contains("vscode-stable-")));

        let updater = rules
            .iter()
            .find(|r| r.id == "vscode-updater-temp")
            .expect("vscode-updater-temp missing");
        assert!(!updater.guard_eligible);
        assert_eq!(updater.min_age_days, Some(3));
        assert_eq!(updater.paths, vec![r"%LOCALAPPDATA%\Temp\vscode-stable-*"]);

        let automatic: Vec<_> = rules.iter().filter(|rule| rule.guard_eligible).collect();
        assert_eq!(automatic.len(), 1);
        assert_eq!(automatic[0].id, "win-wslg-rdclient-etl");
        assert_eq!(
            automatic[0].paths,
            vec![r"%LOCALAPPDATA%\Temp\DiagOutputDir\*.etl"]
        );
    }
}
