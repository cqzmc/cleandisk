pub mod db;
pub mod quarantine;
pub mod recycle_bin;

pub use db::{VaultError, VaultItem, VaultMode, VaultSession, VaultStatus, VaultStore};
pub use quarantine::{
    permanent_delete_tree_cancelable, purge_session, quarantine_paths_with_mode,
    quarantine_paths_with_mode_cancelable, reconcile_interrupted_moves, rollback_item_as_copy,
    rollback_session, rollback_session_items, safe_remove_tree_no_follow, QuarantineReport,
    RemoveTreeOutcome, RollbackReport,
};
pub use recycle_bin::{
    check_recycle_bin_quota, list_user_recycle_bin, parse_recycle_bin_index, preflight_recycle_bin,
    purge_recycle_bin_entries, send_to_recycle_bin_checked, RecycleBinEntry, RecycleBinPurgeReport,
    RecycleBinQuotaInfo, RecycleOutcome,
};
mod recovery_index;
#[cfg(windows)]
mod recycle_sink;
pub use recovery_index::{rebuild_recovery_index, RebuiltRecoveryIndex};
