pub mod app_protector;
pub mod approval;
pub mod asar_verifier;
pub mod lock_detector;
pub mod mutex;

pub use app_protector::{AppProtector, ProtectionVerdict};
pub use approval::{
    compute_approval_hash, verify_plan, CleanActionItem, CleanPlan, PlanVerifyError,
};
pub use asar_verifier::{
    sweep_electron_apps, verify_single_asar, AsarAppReport, AsarHealthStatus, MissingKind,
};
pub use lock_detector::{
    detect_file_locks, find_active_required_processes, infer_required_closed_processes,
    merge_required_closed_processes, snapshot_running_process_names, LockingProcess,
};
pub use mutex::MutationLockGuard;
