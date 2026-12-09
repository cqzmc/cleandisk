use cleandisk_core::RiskTier;
use cleandisk_rules::RuleAction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanVerifyError {
    #[error("Plan canonical hash mismatch (plan file may have been tampered with): expected {expected}, actual {actual}")]
    TamperedPlan { expected: String, actual: String },
    #[error(
        "Provided approval hash does not match plan hash: expected {expected}, got {provided}"
    )]
    ApprovalMismatch { expected: String, provided: String },
    #[error("Failed to parse authorized PlanCanonical payload: {0}")]
    InvalidCanonicalPayload(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanActionItem {
    pub rule_id: String,
    pub path: String,
    pub tier: RiskTier,
    pub action: RuleAction,
    pub estimated_bytes: u64,
    pub estimated_files: u64,
    pub need_admin: bool,
    #[serde(default)]
    pub min_age_minutes: Option<u64>,
    #[serde(default)]
    pub min_age_days: Option<u64>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    #[serde(default)]
    pub required_closed_processes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanPlan {
    pub generated_at: String,
    pub scan_stamp: String,
    pub approval_hash: String,
    /// Canonical string covered by `approval_hash`. Execution MUST parse actions ONLY from this field!
    pub plan_canonical: String,
    pub total_bytes: u64,
    /// Human-readable preview copy; ignored at execution time in favor of `plan_canonical`.
    pub actions_preview: Vec<CleanActionItem>,
}

impl CleanPlan {
    pub fn build(scan_stamp: String, actions: Vec<CleanActionItem>) -> Self {
        let total_bytes: u64 = actions.iter().map(|a| a.estimated_bytes).sum();
        let json = serde_json::to_string(&actions).expect("CleanActionItem serialization");
        let plan_canonical = format!("{scan_stamp}|{json}");
        let approval_hash = compute_approval_hash(&plan_canonical);

        Self {
            generated_at: chrono::Utc::now().to_rfc3339(),
            scan_stamp,
            approval_hash,
            plan_canonical,
            total_bytes,
            actions_preview: actions,
        }
    }
}

pub fn compute_approval_hash(canonical: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..16].to_string()
}

/// Gate 5: Recomputes SHA-256 over `plan_canonical`, compares against BOTH `plan.approval_hash`
/// AND user-supplied `provided_hash`, and parses executable actions exclusively from `plan_canonical`.
pub fn verify_plan(
    plan: &CleanPlan,
    provided_hash: &str,
) -> Result<Vec<CleanActionItem>, PlanVerifyError> {
    let recomputed = compute_approval_hash(&plan.plan_canonical);
    if recomputed != plan.approval_hash {
        return Err(PlanVerifyError::TamperedPlan {
            expected: plan.approval_hash.clone(),
            actual: recomputed,
        });
    }

    if provided_hash.trim() != plan.approval_hash {
        return Err(PlanVerifyError::ApprovalMismatch {
            expected: plan.approval_hash.clone(),
            provided: provided_hash.trim().to_string(),
        });
    }

    let (_, json_part) = plan
        .plan_canonical
        .split_once('|')
        .ok_or_else(|| PlanVerifyError::InvalidCanonicalPayload("missing '|' delimiter".into()))?;

    serde_json::from_str::<Vec<CleanActionItem>>(json_part)
        .map_err(|e| PlanVerifyError::InvalidCanonicalPayload(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_tampered_canonical_and_ignores_tampered_preview() {
        let plan = CleanPlan::build(
            "20261207-143000".into(),
            vec![CleanActionItem {
                rule_id: "win-user-temp-old".into(),
                path: r"C:\Users\dev\AppData\Local\Temp".into(),
                tier: RiskTier::L4,
                action: RuleAction::Quarantine,
                estimated_bytes: 1024,
                estimated_files: 3,
                need_admin: false,
                min_age_minutes: None,
                min_age_days: None,
                exclude_patterns: Vec::new(),
                required_closed_processes: vec!["chrome.exe".into()],
            }],
        );
        let valid_hash = plan.approval_hash.clone();

        // Gate 3a: Tampering with human preview does NOT affect authorized actions!
        let mut tampered_preview = plan.clone();
        tampered_preview.actions_preview[0].path = r"C:\Windows\System32".into();
        tampered_preview.actions_preview[0]
            .required_closed_processes
            .clear();
        let authorized = verify_plan(&tampered_preview, &valid_hash).unwrap();
        assert_eq!(authorized[0].path, r"C:\Users\dev\AppData\Local\Temp");
        assert_eq!(authorized[0].required_closed_processes, vec!["chrome.exe"]);

        // Gate 3b: Tampering with PlanCanonical (including stripping required_closed_processes) fails!
        let mut tampered_canon = plan.clone();
        tampered_canon.plan_canonical = tampered_canon.plan_canonical.replace("chrome.exe", "");
        assert!(matches!(
            verify_plan(&tampered_canon, &valid_hash),
            Err(PlanVerifyError::TamperedPlan { .. })
        ));

        // Gate 2: Wrong user approval hash fails!
        assert!(matches!(
            verify_plan(&plan, "deadbeefdeadbeef"),
            Err(PlanVerifyError::ApprovalMismatch { .. })
        ));
    }
}
