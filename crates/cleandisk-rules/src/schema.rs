use cleandisk_core::{RiskTier, RuleCategory};
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuleError {
    #[error("Failed to parse TOML rule pack '{pack}': {source}")]
    Parse {
        pack: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("Rule safety invariant violated in '{rule_id}': {reason}")]
    SafetyInvariant { rule_id: String, reason: String },
    #[error("Invalid regex '{pattern}': {source}")]
    InvalidRegex {
        pattern: String,
        #[source]
        source: regex::Error,
    },
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    Protect,
    Quarantine,
    RecycleBin,
    DehydrateCloud,
    OsApiDism,
    OsApiCleanmgr,
    OsApiDeleteProfile,
    RelocateRecommend,
    InAppGuideOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebuildCost {
    None,
    Instant,
    Redownload,
    Lossy,
    Irreversible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RulePack {
    pub pack_id: String,
    pub version: String,
    pub name_en: String,
    pub name_zh: String,
    #[serde(default)]
    pub protect_prefixes: Vec<String>,
    #[serde(default)]
    pub protect_regexes: Vec<String>,
    #[serde(default)]
    pub protect_filenames: Vec<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name_en: String,
    pub name_zh: String,
    pub tier: RiskTier,
    pub category: RuleCategory,
    pub action: RuleAction,
    pub rebuild_cost: RebuildCost,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    #[serde(default)]
    pub match_dir_name: Option<String>,
    #[serde(default)]
    pub require_sibling_files: Vec<String>,
    #[serde(default)]
    pub forbid_inside_app_bundle: bool,
    #[serde(default)]
    pub forbid_live_reparse_target: bool,
    #[serde(default)]
    pub min_age_minutes: Option<u64>,
    #[serde(default)]
    pub min_age_days: Option<u64>,
    #[serde(default)]
    pub need_admin: bool,
    #[serde(default)]
    pub guard_eligible: bool,
    #[serde(default)]
    pub opt_in_only: bool,
    #[serde(default)]
    pub required_closed_processes: Vec<String>,
    pub description_en: String,
    pub description_zh: String,
}

#[derive(Debug, Clone, Default)]
pub struct ProtectionConfig {
    pub prefixes: Vec<String>,
    pub regexes: Vec<String>,
    pub filenames: Vec<String>,
    /// Explicitly curated safe cache subpaths from built-in rules that may sit inside a
    /// dynamically discovered `InstallLocation` (e.g. `%USERPROFILE%\.bun\install\cache`
    /// inside Bun's `%USERPROFILE%\.bun` install root). Never bypasses L0 prefixes, regexes,
    /// or protected filenames.
    pub curated_cache_prefixes: Vec<String>,
}

impl RulePack {
    /// Enforces hard safety invariants at rule-pack load time.
    /// Prevents bare directory-name rules (such as node_modules/dist/tmp) from ever loading
    /// without explicit project-root context and app-bundle protection.
    pub fn validate(&self) -> Result<(), RuleError> {
        for pat in &self.protect_regexes {
            Regex::new(pat).map_err(|source| RuleError::InvalidRegex {
                pattern: pat.clone(),
                source,
            })?;
        }

        let hardcoded_user_re = Regex::new(r"(?i)^[a-z]:\\users\\[^%\\]+").unwrap();

        for rule in &self.rules {
            if rule.id.is_empty()
                || !rule
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            {
                return Err(RuleError::SafetyInvariant {
                    rule_id: rule.id.clone(),
                    reason:
                        "Rule IDs must contain only ASCII letters, digits, hyphens or underscores"
                            .into(),
                });
            }
            if rule.tier == RiskTier::L0 && rule.action != RuleAction::Protect {
                return Err(RuleError::SafetyInvariant {
                    rule_id: rule.id.clone(),
                    reason: "L0 rules must always use action = 'protect'".into(),
                });
            }

            if rule.tier == RiskTier::L1
                && matches!(rule.action, RuleAction::Quarantine | RuleAction::RecycleBin)
            {
                return Err(RuleError::SafetyInvariant {
                    rule_id: rule.id.clone(),
                    reason: "L1 OS-managed stores cannot use direct quarantine/recycle_bin; must use OS API or guide"
                        .into(),
                });
            }

            if rule.guard_eligible {
                let has_positive_age = rule.min_age_minutes.is_some_and(|m| m > 0)
                    || rule.min_age_days.is_some_and(|d| d > 0);
                if !has_positive_age {
                    return Err(RuleError::SafetyInvariant {
                        rule_id: rule.id.clone(),
                        reason: "guard_eligible = true rules MUST explicitly declare positive min_age_minutes or min_age_days"
                            .into(),
                    });
                }
                if rule.tier != RiskTier::L4
                    || rule.action != RuleAction::Quarantine
                    || rule.opt_in_only
                    || rule.need_admin
                    || rule.paths.is_empty()
                {
                    return Err(RuleError::SafetyInvariant {
                        rule_id: rule.id.clone(),
                        reason: "Scheduled cleanup requires an explicit L4 quarantine rule without opt-in or elevation".into(),
                    });
                }
            }

            if rule.match_dir_name.is_some() {
                if rule.require_sibling_files.is_empty() {
                    return Err(RuleError::SafetyInvariant {
                        rule_id: rule.id.clone(),
                        reason: "match_dir_name rules MUST declare non-empty require_sibling_files (anti-misdelete invariant)"
                            .into(),
                    });
                }
                if !rule.forbid_inside_app_bundle || !rule.forbid_live_reparse_target {
                    return Err(RuleError::SafetyInvariant {
                        rule_id: rule.id.clone(),
                        reason: "match_dir_name rules MUST set forbid_inside_app_bundle = true and forbid_live_reparse_target = true"
                            .into(),
                    });
                }
            }

            for p in &rule.paths {
                if hardcoded_user_re.is_match(p) {
                    return Err(RuleError::SafetyInvariant {
                        rule_id: rule.id.clone(),
                        reason: format!(
                            "Hardcoded user path '{p}' is forbidden in rule packs; use %USERPROFILE% / %LOCALAPPDATA% / %APPDATA%"
                        ),
                    });
                }
            }
        }

        Ok(())
    }
}
