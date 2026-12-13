use std::sync::{Arc, Mutex};
use windows::core::{implement, Result, HRESULT, PCWSTR};
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::UI::Shell::{
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, SICHINT_CANONICAL,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};

use crate::recycle_bin::RecycleOutcome;

#[derive(Default)]
pub struct RecycleReceipt {
    pub started: bool,
    pub outcome: Option<RecycleOutcome>,
}

#[implement(IFileOperationProgressSink)]
pub struct RecycleSink(pub Arc<Mutex<RecycleReceipt>>, pub IShellItem);

impl IFileOperationProgressSink_Impl for RecycleSink_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Option<&IShellItem>) -> Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            return Err(E_ABORT.into());
        }
        self.0.lock().unwrap().started = true;
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        source: Option<&IShellItem>,
        result: HRESULT,
        recycled_item: Option<&IShellItem>,
    ) -> Result<()> {
        let is_original_item = source.is_some_and(|item| unsafe {
            self.1
                .Compare(item, SICHINT_CANONICAL.0 as u32)
                .is_ok_and(|order| order == 0)
        });
        if !is_original_item {
            return Ok(());
        }
        let outcome = if result.is_ok() && recycled_item.is_some() {
            RecycleOutcome::Recycled
        } else {
            RecycleOutcome::Unverified
        };
        self.0.lock().unwrap().outcome = Some(outcome);
        if outcome == RecycleOutcome::Unverified {
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }

    fn PreRenameItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreNewItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}
