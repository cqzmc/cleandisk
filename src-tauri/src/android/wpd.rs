use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, GUID, HRESULT, HSTRING, PCWSTR, PROPVARIANT, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Get_Device_Interface_ListW,
    CM_Get_Device_Interface_List_SizeW, CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, S_OK};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

type Result<T> = std::result::Result<T, String>;
const MAX_CHILDREN: usize = 100_000;
const ENUM_PAGE_SIZE: usize = 256;
pub(super) const BULK_BATCH_SIZE: usize = 256;
const BULK_MIN_BATCH: usize = 4;
const FORMAT_BULK_MIN_CHILDREN: usize = 16;

pub(super) struct Com;

impl Com {
    pub fn init() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(error)?
        };
        Ok(Self)
    }

    pub fn init_shell() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok()
                .map_err(error)?
        };
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn error(err: windows::core::Error) -> String {
    format!("Windows Portable Devices: {err}")
}

fn take_string(value: PWSTR) -> String {
    // WPD allocates returned strings with the COM task allocator.
    unsafe {
        if value.is_null() {
            return String::new();
        }
        let string = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0.cast()));
        string
    }
}

fn string(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> String {
    unsafe {
        values
            .GetStringValue(key)
            .map(take_string)
            .unwrap_or_default()
    }
}

fn timestamp(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    let value = unsafe { values.GetValue(key) }.ok()?;
    let raw = unsafe { value.as_raw().Anonymous.Anonymous };
    // WPD file dates use OLE Automation dates, represented as local calendar values.
    if raw.vt != 7 {
        return None;
    }
    let days = unsafe { raw.Anonymous.date };
    if !(0.0..150_000.0).contains(&days) || days == 0.0 {
        return None;
    }
    let epoch = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?;
    epoch
        .checked_add_signed(chrono::Duration::milliseconds(
            (days * 86_400_000.0).round() as i64,
        ))
        .map(|date| date.format("%Y-%m-%dT%H:%M:%S").to_string())
}

fn managed_devices() -> Result<Vec<String>> {
    unsafe {
        let manager: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER).map_err(error)?;
        let _ = manager.RefreshDeviceList();
        let mut count = 0;
        manager.GetDevices(null_mut(), &mut count).map_err(error)?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut ids = vec![PWSTR::null(); count as usize];
        let result = manager.GetDevices(ids.as_mut_ptr(), &mut count);
        let ids = ids.into_iter().map(take_string).collect::<Vec<_>>();
        result.map_err(error)?;
        Ok(ids)
    }
}

fn present_interfaces() -> Result<Vec<String>> {
    // The Configuration Manager sees present WPD interfaces even when the WPD manager's list lags.
    for _ in 0..3 {
        let mut len = 0;
        let status = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &GUID_DEVINTERFACE_WPD,
                PCWSTR::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if status != CR_SUCCESS {
            return Err(format!("Windows portable device discovery: {status:?}"));
        }
        let mut buffer = vec![0_u16; len as usize];
        let status = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_WPD,
                PCWSTR::null(),
                &mut buffer,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if status == CR_BUFFER_SMALL {
            continue;
        }
        if status != CR_SUCCESS {
            return Err(format!("Windows portable device discovery: {status:?}"));
        }
        return Ok(buffer
            .split(|unit| *unit == 0)
            .filter(|entry| !entry.is_empty())
            .map(String::from_utf16_lossy)
            .collect());
    }
    Ok(Vec::new())
}

pub(super) fn has_present_usb_device() -> bool {
    // The WPD setup class also includes devices whose public interface is not ready yet.
    let class = HSTRING::from("{eec5ad98-8080-425f-922a-dabf3de3f69a}");
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    for _ in 0..3 {
        let mut len = 0;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, &class, flags) } != CR_SUCCESS {
            return false;
        }
        let mut buffer = vec![0_u16; len as usize];
        let status = unsafe { CM_Get_Device_ID_ListW(&class, &mut buffer, flags) };
        if status != CR_BUFFER_SMALL {
            return status == CR_SUCCESS
                && buffer.split(|unit| *unit == 0).any(|id| {
                    String::from_utf16_lossy(id)
                        .to_ascii_lowercase()
                        .starts_with("usb\\vid_")
                });
        }
    }
    false
}

pub(super) fn usb_devices() -> Result<Vec<String>> {
    let managed = managed_devices();
    let present = present_interfaces();
    if let (Err(error), Err(_)) = (&managed, &present) {
        return Err(error.clone());
    }
    let mut seen = std::collections::HashSet::new();
    Ok(managed
        .unwrap_or_default()
        .into_iter()
        .chain(present.unwrap_or_default())
        .filter(|id| {
            let normalized = id.to_ascii_lowercase();
            normalized.contains("usb#vid_") && seen.insert(normalized)
        })
        .collect())
}

#[derive(Clone)]
pub(super) struct Object {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub persistent: String,
    pub size: Option<u64>,
    pub time: Option<String>,
    pub time_modified: bool,
    pub folder: bool,
    pub functional: bool,
    pub protected: bool,
    pub deletable: bool,
}

fn object_from_values(id: &str, values: &IPortableDeviceValues) -> Result<Object> {
    unsafe {
        let kind = values
            .GetGuidValue(&WPD_OBJECT_CONTENT_TYPE)
            .map_err(error)?;
        let mut name = string(values, &WPD_OBJECT_ORIGINAL_FILE_NAME);
        if name.is_empty() {
            name = string(values, &WPD_OBJECT_NAME);
        }
        let flag = |key| values.GetBoolValue(key).is_ok_and(|value| value.as_bool());
        let modified = timestamp(values, &WPD_OBJECT_DATE_MODIFIED);
        let time_modified = modified.is_some();
        Ok(Object {
            id: id.into(),
            name,
            parent: string(values, &WPD_OBJECT_PARENT_ID),
            persistent: string(values, &WPD_OBJECT_PERSISTENT_UNIQUE_ID),
            size: values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE).ok(),
            time: modified.or_else(|| timestamp(values, &WPD_OBJECT_DATE_CREATED)),
            time_modified,
            folder: kind == WPD_CONTENT_TYPE_FOLDER,
            functional: kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT,
            protected: flag(&WPD_OBJECT_ISHIDDEN) || flag(&WPD_OBJECT_ISSYSTEM),
            // WPD only requires CAN_DELETE when the object is not deletable.
            deletable: values
                .GetBoolValue(&WPD_OBJECT_CAN_DELETE)
                .map_or(true, |value| value.as_bool()),
        })
    }
}

#[derive(Clone)]
pub(super) struct SiblingStub {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub folder: bool,
}

#[derive(Clone)]
pub(super) struct CancelHandle(IPortableDevice);

// SAFETY: `Device::open` creates `PortableDeviceFTM` (Free-Threaded Marshaler) in MTA,
// and `IPortableDevice::Cancel` is explicitly designed by WPD to cancel pending I/O
// from another thread.
unsafe impl Send for CancelHandle {}
unsafe impl Sync for CancelHandle {}

impl CancelHandle {
    pub fn cancel(&self) {
        unsafe {
            let _ = self.0.Cancel();
        }
    }
}

fn stub_from_values(id: &str, values: &IPortableDeviceValues) -> Result<SiblingStub> {
    unsafe {
        let kind = values
            .GetGuidValue(&WPD_OBJECT_CONTENT_TYPE)
            .map_err(error)?;
        let mut name = string(values, &WPD_OBJECT_ORIGINAL_FILE_NAME);
        if name.is_empty() {
            name = string(values, &WPD_OBJECT_NAME);
        }
        Ok(SiblingStub {
            id: id.into(),
            name,
            parent: string(values, &WPD_OBJECT_PARENT_ID),
            folder: kind == WPD_CONTENT_TYPE_FOLDER,
        })
    }
}

type BulkObjects = HashMap<String, Option<Object>>;

#[implement(IPortableDevicePropertiesBulkCallback)]
struct BulkCallback {
    objects: Mutex<BulkObjects>,
    expected_parent: Option<String>,
    cancelled: Arc<AtomicBool>,
    result: mpsc::SyncSender<(HRESULT, BulkObjects)>,
}

impl IPortableDevicePropertiesBulkCallback_Impl for BulkCallback_Impl {
    fn OnStart(&self, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnProgress(
        &self,
        _: *const GUID,
        results: Option<&IPortableDeviceValuesCollection>,
    ) -> windows::core::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Some(results) = results else {
            return Ok(());
        };
        if let Ok(mut objects) = self.objects.lock() {
            let mut count = 0;
            unsafe { results.GetCount(std::ptr::from_mut(&mut count))? };
            for index in 0..count {
                if self.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let values = unsafe { results.GetAt(index)? };
                let id = string(&values, &WPD_OBJECT_ID);
                if id.is_empty() {
                    continue;
                }
                if let Some(ref parent) = self.expected_parent {
                    if id == *parent {
                        continue;
                    }
                }
                let object = object_from_values(&id, &values).ok().filter(|entry| {
                    !entry.name.is_empty()
                        && !entry.parent.is_empty()
                        && (entry.folder || entry.functional || entry.size.is_some())
                });
                if let (Some(ref expected), Some(ref obj)) = (&self.expected_parent, &object) {
                    if obj.parent != *expected {
                        continue;
                    }
                }
                // When properties arrive in multiple pieces, use the single-object fallback.
                objects
                    .entry(id)
                    .and_modify(|value| *value = None)
                    .or_insert(object);
            }
        }
        Ok(())
    }

    fn OnEnd(&self, _: *const GUID, status: HRESULT) -> windows::core::Result<()> {
        if let Ok(mut objects) = self.objects.lock() {
            let _ = self
                .result
                .try_send((status, std::mem::take(&mut *objects)));
        }
        Ok(())
    }
}

type BulkStubs = HashMap<String, Option<SiblingStub>>;

#[implement(IPortableDevicePropertiesBulkCallback)]
struct BulkStubCallback {
    stubs: Mutex<BulkStubs>,
    expected_parent: Option<String>,
    cancelled: Arc<AtomicBool>,
    result: mpsc::SyncSender<(HRESULT, BulkStubs)>,
}

impl IPortableDevicePropertiesBulkCallback_Impl for BulkStubCallback_Impl {
    fn OnStart(&self, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnProgress(
        &self,
        _: *const GUID,
        results: Option<&IPortableDeviceValuesCollection>,
    ) -> windows::core::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Some(results) = results else {
            return Ok(());
        };
        if let Ok(mut stubs) = self.stubs.lock() {
            let mut count = 0;
            unsafe { results.GetCount(std::ptr::from_mut(&mut count))? };
            for index in 0..count {
                if self.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let values = unsafe { results.GetAt(index)? };
                let id = string(&values, &WPD_OBJECT_ID);
                if id.is_empty() {
                    continue;
                }
                if let Some(ref parent) = self.expected_parent {
                    if id == *parent {
                        continue;
                    }
                }
                let stub = stub_from_values(&id, &values)
                    .ok()
                    .filter(|entry| !entry.name.is_empty() && !entry.parent.is_empty());
                if let (Some(ref expected), Some(ref s)) = (&self.expected_parent, &stub) {
                    if s.parent != *expected {
                        continue;
                    }
                }
                stubs
                    .entry(id)
                    .and_modify(|value| *value = None)
                    .or_insert(stub);
            }
        }
        Ok(())
    }

    fn OnEnd(&self, _: *const GUID, status: HRESULT) -> windows::core::Result<()> {
        if let Ok(mut stubs) = self.stubs.lock() {
            let _ = self.result.try_send((status, std::mem::take(&mut *stubs)));
        }
        Ok(())
    }
}

pub(super) struct Storage {
    pub id: String,
    pub persistent: String,
    pub capacity: Option<u64>,
    pub free: Option<u64>,
}

pub(super) struct Device {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    resources: IPortableDeviceResources,
    bulk_enabled: Cell<bool>,
    bulk_failures: Cell<u8>,
    format_bulk_enabled: Cell<bool>,
    format_bulk_failures: Cell<u8>,
    object_keys: IPortableDeviceKeyCollection,
    light_keys: IPortableDeviceKeyCollection,
    pub name: String,
    pub model: String,
    pub manufacturer: String,
}

impl Device {
    pub fn open(id: &str, write: bool) -> Result<Self> {
        unsafe {
            let client: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                    .map_err(error)?;
            client
                .SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("CleanDisk"))
                .map_err(error)?;
            let access = GENERIC_READ.0 | if write { GENERIC_WRITE.0 } else { 0 };
            client
                .SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, access)
                .map_err(error)?;
            client
                .SetUnsignedIntegerValue(
                    &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                    SECURITY_IMPERSONATION.0,
                )
                .map_err(error)?;
            let device: IPortableDevice =
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER).map_err(error)?;
            device
                .Open(&HSTRING::from(id), &client)
                .map_err(|err| format!("Opening USB file transfer: {}", error(err)))?;
            let content = device.Content().map_err(error)?;
            let properties = content.Properties().map_err(error)?;
            let resources = content.Transfer().map_err(error)?;
            let root = properties
                .GetValues(WPD_DEVICE_OBJECT_ID, None::<&IPortableDeviceKeyCollection>)
                .map_err(error)?;
            let protocol = string(&root, &WPD_DEVICE_PROTOCOL).to_ascii_lowercase();
            let transport = root.GetUnsignedIntegerValue(&WPD_DEVICE_TRANSPORT).ok();
            if !(protocol.is_empty()
                || protocol.contains("mtp")
                || protocol.contains("media transfer protocol"))
                || transport.is_some_and(|value| value > 1)
            {
                return Err("The device is not using USB file transfer.".into());
            }
            let name = string(&root, &WPD_DEVICE_FRIENDLY_NAME);
            let model = string(&root, &WPD_DEVICE_MODEL);
            let manufacturer = string(&root, &WPD_DEVICE_MANUFACTURER);
            let object_keys: IPortableDeviceKeyCollection =
                CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(error)?;
            for key in [
                WPD_OBJECT_ID,
                WPD_OBJECT_NAME,
                WPD_OBJECT_ORIGINAL_FILE_NAME,
                WPD_OBJECT_PARENT_ID,
                WPD_OBJECT_PERSISTENT_UNIQUE_ID,
                WPD_OBJECT_SIZE,
                WPD_OBJECT_CONTENT_TYPE,
                WPD_OBJECT_ISHIDDEN,
                WPD_OBJECT_ISSYSTEM,
                WPD_OBJECT_CAN_DELETE,
                WPD_OBJECT_DATE_MODIFIED,
                WPD_OBJECT_DATE_CREATED,
            ] {
                object_keys.Add(&key).map_err(error)?;
            }
            let light_keys: IPortableDeviceKeyCollection =
                CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(error)?;
            for key in [
                WPD_OBJECT_ID,
                WPD_OBJECT_NAME,
                WPD_OBJECT_ORIGINAL_FILE_NAME,
                WPD_OBJECT_PARENT_ID,
                WPD_OBJECT_CONTENT_TYPE,
            ] {
                light_keys.Add(&key).map_err(error)?;
            }
            Ok(Self {
                device,
                content,
                properties,
                resources,
                bulk_enabled: Cell::new(true),
                bulk_failures: Cell::new(0),
                format_bulk_enabled: Cell::new(true),
                format_bulk_failures: Cell::new(0),
                object_keys,
                light_keys,
                name,
                model,
                manufacturer,
            })
        }
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle(self.device.clone())
    }

    pub fn internal_storage(&self) -> Result<Storage> {
        let mut storages = Vec::new();
        for id in self.child_ids("DEVICE", None)? {
            let values = unsafe {
                self.properties
                    .GetValues(&HSTRING::from(&id), None::<&IPortableDeviceKeyCollection>)
            };
            let Ok(values) = values else {
                continue;
            };
            unsafe {
                if values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY).ok()
                    != Some(WPD_FUNCTIONAL_CATEGORY_STORAGE)
                    || values.GetUnsignedIntegerValue(&WPD_STORAGE_TYPE).ok()
                        != Some(WPD_STORAGE_TYPE_FIXED_RAM.0 as u32)
                {
                    continue;
                }
                if !self.has_android_folder(&id)? {
                    continue;
                }
                storages.push(Storage {
                    id,
                    persistent: string(&values, &WPD_OBJECT_PERSISTENT_UNIQUE_ID),
                    capacity: values
                        .GetUnsignedLargeIntegerValue(&WPD_STORAGE_CAPACITY)
                        .ok(),
                    free: values
                        .GetUnsignedLargeIntegerValue(&WPD_STORAGE_FREE_SPACE_IN_BYTES)
                        .ok(),
                });
            }
        }
        if storages.len() != 1 {
            return Err("Phone shared storage could not be identified. Unlock the device and allow USB file transfer.".into());
        }
        Ok(storages.remove(0))
    }

    fn has_android_folder(&self, storage_id: &str) -> Result<bool> {
        let ids = self.child_ids(storage_id, None)?;
        if ids.is_empty() {
            return Ok(false);
        }
        let no_cancel = AtomicBool::new(false);
        if ids.len() >= BULK_MIN_BATCH && self.bulk_enabled.get() {
            if let Ok(stubs) = self.bulk_stubs_by_list(&ids, &no_cancel) {
                if stubs
                    .values()
                    .flatten()
                    .any(|stub| stub.folder && stub.name.eq_ignore_ascii_case("Android"))
                {
                    return Ok(true);
                }
                if stubs.values().filter(|v| v.is_some()).count() == ids.len() {
                    return Ok(false);
                }
            }
        }
        for id in ids {
            let values = unsafe {
                self.properties
                    .GetValues(&HSTRING::from(id), &self.light_keys)
            };
            let Ok(values) = values else {
                continue;
            };
            let folder = unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.ok()
                == Some(WPD_CONTENT_TYPE_FOLDER);
            if folder
                && [WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_NAME]
                    .iter()
                    .any(|key| string(&values, key).eq_ignore_ascii_case("Android"))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn child_ids(&self, parent: &str, cancel: Option<&AtomicBool>) -> Result<Vec<String>> {
        if let Some(cancel) = cancel {
            super::check_cancel(cancel)?;
        }
        unsafe {
            let enumeration = self
                .content
                .EnumObjects(0, &HSTRING::from(parent), None::<&IPortableDeviceValues>)
                .map_err(error)?;
            let mut ids = Vec::new();
            let mut batch = vec![PWSTR::null(); ENUM_PAGE_SIZE];
            loop {
                if let Some(cancel) = cancel {
                    super::check_cancel(cancel)?;
                }
                batch.fill(PWSTR::null());
                let mut count = 0;
                let status = enumeration.Next(&mut batch, &mut count);
                let mut page = Vec::with_capacity(count as usize);
                for slot in &mut batch {
                    if !slot.is_null() {
                        let s = take_string(*slot);
                        *slot = PWSTR::null();
                        if !s.is_empty() {
                            page.push(s);
                        }
                    }
                }
                status.ok().map_err(error)?;
                if page.len() != count as usize || ids.len() + page.len() > MAX_CHILDREN {
                    return Err("Invalid or oversized device enumeration.".into());
                }
                ids.append(&mut page);
                if (count as usize) < ENUM_PAGE_SIZE {
                    break;
                }
            }
            Ok(ids)
        }
    }

    pub fn child_ids_cancellable(&self, parent: &str, cancel: &AtomicBool) -> Result<Vec<String>> {
        self.child_ids(parent, Some(cancel))
    }

    pub fn object(&self, id: &str) -> Result<Object> {
        let values = unsafe {
            self.properties
                .GetValues(&HSTRING::from(id), &self.object_keys)
        }
        .map_err(error)?;
        object_from_values(id, &values)
    }

    fn object_stub(&self, id: &str) -> Result<SiblingStub> {
        let values = unsafe {
            self.properties
                .GetValues(&HSTRING::from(id), &self.light_keys)
        }
        .map_err(error)?;
        stub_from_values(id, &values)
    }

    fn wait_bulk<T>(
        bulk: &IPortableDevicePropertiesBulk,
        context: &GUID,
        receiver: &mpsc::Receiver<(HRESULT, T)>,
        cb_cancelled: &AtomicBool,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<T> {
        let started = Instant::now();
        loop {
            if super::check_cancel(cancel).is_err() {
                cb_cancelled.store(true, Ordering::Relaxed);
                let _ = unsafe { bulk.Cancel(context) };
                return super::check_cancel(cancel).map(|_| unreachable!());
            }
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok((status, payload)) => {
                    super::check_cancel(cancel)?;
                    return status.ok().map(|_| payload).map_err(error);
                }
                Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() < timeout => continue,
                Err(_) => {
                    cb_cancelled.store(true, Ordering::Relaxed);
                    let _ = unsafe { bulk.Cancel(context) };
                    super::check_cancel(cancel)?;
                    return Err("Bulk WPD query did not complete.".into());
                }
            }
        }
    }

    fn build_id_collection(ids: &[String]) -> Result<IPortableDevicePropVariantCollection> {
        unsafe {
            let targets: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(error)?;
            // WPD strictly requires VT_LPWSTR for object IDs (PROPVARIANT::from(&str) creates VT_BSTR).
            let value: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                    .map_err(error)?;
            for id in ids {
                value
                    .SetStringValue(&WPD_OBJECT_ID, &HSTRING::from(id))
                    .map_err(error)?;
                targets
                    .Add(&value.GetValue(&WPD_OBJECT_ID).map_err(error)?)
                    .map_err(error)?;
            }
            Ok(targets)
        }
    }

    fn bulk_objects_by_list(&self, ids: &[String], cancel: &AtomicBool) -> Result<BulkObjects> {
        super::check_cancel(cancel)?;
        let bulk = self
            .properties
            .cast::<IPortableDevicePropertiesBulk>()
            .map_err(error)?;
        let (result, receiver) = mpsc::sync_channel(1);
        let cb_cancelled = Arc::new(AtomicBool::new(false));
        let callback: IPortableDevicePropertiesBulkCallback = BulkCallback {
            objects: Mutex::default(),
            expected_parent: None,
            cancelled: cb_cancelled.clone(),
            result,
        }
        .into();
        let targets = Self::build_id_collection(ids)?;
        let context = unsafe {
            let context = bulk
                .QueueGetValuesByObjectList(&targets, &self.object_keys, &callback)
                .map_err(error)?;
            if let Err(failure) = bulk.Start(&context) {
                let _ = bulk.Cancel(&context);
                return Err(error(failure));
            }
            context
        };
        Self::wait_bulk(
            &bulk,
            &context,
            &receiver,
            &cb_cancelled,
            cancel,
            Duration::from_secs(15),
        )
    }

    fn bulk_objects_by_format(
        &self,
        parent: &str,
        expected_count: usize,
        cancel: &AtomicBool,
    ) -> Result<BulkObjects> {
        super::check_cancel(cancel)?;
        let bulk = self
            .properties
            .cast::<IPortableDevicePropertiesBulk>()
            .map_err(error)?;
        let (result, receiver) = mpsc::sync_channel(1);
        let cb_cancelled = Arc::new(AtomicBool::new(false));
        let callback: IPortableDevicePropertiesBulkCallback = BulkCallback {
            objects: Mutex::default(),
            expected_parent: Some(parent.to_string()),
            cancelled: cb_cancelled.clone(),
            result,
        }
        .into();
        let context = unsafe {
            let context = bulk
                .QueueGetValuesByObjectFormat(
                    &WPD_OBJECT_FORMAT_ALL,
                    &HSTRING::from(parent),
                    1,
                    &self.object_keys,
                    &callback,
                )
                .map_err(error)?;
            if let Err(failure) = bulk.Start(&context) {
                let _ = bulk.Cancel(&context);
                return Err(error(failure));
            }
            context
        };
        // Scale timeout gently for huge folders (e.g. 10,000 photos in DCIM/Camera), while staying
        // immediately interruptible via 20ms cancel polling + IPortableDevice::Cancel().
        let timeout_secs = (12 + (expected_count / 250) as u64).min(60);
        Self::wait_bulk(
            &bulk,
            &context,
            &receiver,
            &cb_cancelled,
            cancel,
            Duration::from_secs(timeout_secs),
        )
    }

    fn bulk_stubs_by_list(&self, ids: &[String], cancel: &AtomicBool) -> Result<BulkStubs> {
        super::check_cancel(cancel)?;
        let bulk = self
            .properties
            .cast::<IPortableDevicePropertiesBulk>()
            .map_err(error)?;
        let (result, receiver) = mpsc::sync_channel(1);
        let cb_cancelled = Arc::new(AtomicBool::new(false));
        let callback: IPortableDevicePropertiesBulkCallback = BulkStubCallback {
            stubs: Mutex::default(),
            expected_parent: None,
            cancelled: cb_cancelled.clone(),
            result,
        }
        .into();
        let targets = Self::build_id_collection(ids)?;
        let context = unsafe {
            let context = bulk
                .QueueGetValuesByObjectList(&targets, &self.light_keys, &callback)
                .map_err(error)?;
            if let Err(failure) = bulk.Start(&context) {
                let _ = bulk.Cancel(&context);
                return Err(error(failure));
            }
            context
        };
        Self::wait_bulk(
            &bulk,
            &context,
            &receiver,
            &cb_cancelled,
            cancel,
            Duration::from_secs(15),
        )
    }

    fn bulk_stubs_by_format(
        &self,
        parent: &str,
        expected_count: usize,
        cancel: &AtomicBool,
    ) -> Result<BulkStubs> {
        super::check_cancel(cancel)?;
        let bulk = self
            .properties
            .cast::<IPortableDevicePropertiesBulk>()
            .map_err(error)?;
        let (result, receiver) = mpsc::sync_channel(1);
        let cb_cancelled = Arc::new(AtomicBool::new(false));
        let callback: IPortableDevicePropertiesBulkCallback = BulkStubCallback {
            stubs: Mutex::default(),
            expected_parent: Some(parent.to_string()),
            cancelled: cb_cancelled.clone(),
            result,
        }
        .into();
        let context = unsafe {
            let context = bulk
                .QueueGetValuesByObjectFormat(
                    &WPD_OBJECT_FORMAT_ALL,
                    &HSTRING::from(parent),
                    1,
                    &self.light_keys,
                    &callback,
                )
                .map_err(error)?;
            if let Err(failure) = bulk.Start(&context) {
                let _ = bulk.Cancel(&context);
                return Err(error(failure));
            }
            context
        };
        let timeout_secs = (10 + (expected_count / 300) as u64).min(45);
        Self::wait_bulk(
            &bulk,
            &context,
            &receiver,
            &cb_cancelled,
            cancel,
            Duration::from_secs(timeout_secs),
        )
    }

    fn note_bulk_result(&self, succeeded: bool) {
        if succeeded {
            self.bulk_failures.set(0);
        } else {
            let count = self.bulk_failures.get().saturating_add(1);
            self.bulk_failures.set(count);
            if count >= 3 {
                self.bulk_enabled.set(false);
            }
        }
    }

    fn note_format_bulk_result(&self, succeeded: bool) {
        if succeeded {
            self.format_bulk_failures.set(0);
        } else {
            let count = self.format_bulk_failures.get().saturating_add(1);
            self.format_bulk_failures.set(count);
            if count >= 2 {
                self.format_bulk_enabled.set(false);
            }
        }
    }

    /// Fetches full `Object` records for a cross-folder batch of IDs in minimal WPD bulk calls.
    pub fn fetch_objects_batch(
        &self,
        ids: &[String],
        cancel: &AtomicBool,
    ) -> Result<HashMap<String, Object>> {
        let mut resolved = HashMap::with_capacity(ids.len());
        for batch in ids.chunks(BULK_BATCH_SIZE) {
            super::check_cancel(cancel)?;
            let mut bulk_map = if batch.len() >= BULK_MIN_BATCH && self.bulk_enabled.get() {
                match self.bulk_objects_by_list(batch, cancel) {
                    Ok(results) => {
                        let any_ok = results.values().any(Option::is_some);
                        self.note_bulk_result(any_ok);
                        if any_ok {
                            results
                        } else {
                            HashMap::new()
                        }
                    }
                    Err(_) => {
                        super::check_cancel(cancel)?;
                        self.note_bulk_result(false);
                        HashMap::new()
                    }
                }
            } else {
                HashMap::new()
            };
            for id in batch {
                super::check_cancel(cancel)?;
                let object = match bulk_map.remove(id).flatten() {
                    Some(object) => object,
                    None => self.object(id)?,
                };
                resolved.insert(id.clone(), object);
            }
        }
        Ok(resolved)
    }

    /// Scans all known child IDs of a single folder, trying single-transfer `depth=1`
    /// `QueueGetValuesByObjectFormat` first for large folders before falling back to
    /// `QueueGetValuesByObjectList` for any remaining IDs.
    pub fn scan_folder_ids(
        &self,
        parent: &str,
        ids: &[String],
        cancel: &AtomicBool,
        mut visit: impl FnMut(Object) -> Result<()>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut prefetched =
            if ids.len() >= FORMAT_BULK_MIN_CHILDREN && self.format_bulk_enabled.get() {
                match self.bulk_objects_by_format(parent, ids.len(), cancel) {
                    Ok(results) => {
                        let expected_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
                        let matched = results
                            .iter()
                            .filter(|(k, v)| v.is_some() && expected_set.contains(k.as_str()))
                            .count();
                        let good = matched * 2 >= ids.len();
                        self.note_format_bulk_result(good);
                        if matched > 0 {
                            results
                        } else {
                            HashMap::new()
                        }
                    }
                    Err(_) => {
                        super::check_cancel(cancel)?;
                        self.note_format_bulk_result(false);
                        HashMap::new()
                    }
                }
            } else {
                HashMap::new()
            };

        let mut missing = Vec::new();
        for id in ids {
            if !prefetched.get(id).is_some_and(Option::is_some) {
                missing.push(id.clone());
            }
        }
        let mut fallback = if !missing.is_empty() {
            self.fetch_objects_batch(&missing, cancel)?
        } else {
            HashMap::new()
        };

        for id in ids {
            super::check_cancel(cancel)?;
            let object = match prefetched
                .remove(id)
                .flatten()
                .or_else(|| fallback.remove(id))
            {
                Some(object) => object,
                None => self.object(id)?,
            };
            if object.parent != parent {
                return Err("The reported parent changed. Scan the phone again.".into());
            }
            visit(object)?;
        }
        Ok(())
    }

    /// Lightweight cancel-aware sibling fetch (name + folder + parent only) for write-safety
    /// companion and duplicate-name checks without paying 12-key per-object round-trips.
    pub fn sibling_stubs(
        &self,
        parent: &str,
        ids: &[String],
        cancel: &AtomicBool,
    ) -> Result<Vec<SiblingStub>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut prefetched =
            if ids.len() >= FORMAT_BULK_MIN_CHILDREN && self.format_bulk_enabled.get() {
                match self.bulk_stubs_by_format(parent, ids.len(), cancel) {
                    Ok(results) => {
                        let expected_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
                        let matched = results
                            .iter()
                            .filter(|(k, v)| v.is_some() && expected_set.contains(k.as_str()))
                            .count();
                        let good = matched * 2 >= ids.len();
                        self.note_format_bulk_result(good);
                        if matched > 0 {
                            results
                        } else {
                            HashMap::new()
                        }
                    }
                    Err(_) => {
                        super::check_cancel(cancel)?;
                        self.note_format_bulk_result(false);
                        HashMap::new()
                    }
                }
            } else {
                HashMap::new()
            };

        let missing: Vec<String> = ids
            .iter()
            .filter(|id| !prefetched.get(*id).is_some_and(Option::is_some))
            .cloned()
            .collect();
        for batch in missing.chunks(BULK_BATCH_SIZE) {
            super::check_cancel(cancel)?;
            if batch.len() >= BULK_MIN_BATCH && self.bulk_enabled.get() {
                match self.bulk_stubs_by_list(batch, cancel) {
                    Ok(results) => {
                        let any_ok = results.values().any(Option::is_some);
                        self.note_bulk_result(any_ok);
                        for (k, v) in results {
                            if v.is_some() {
                                prefetched.insert(k, v);
                            }
                        }
                    }
                    Err(_) => {
                        super::check_cancel(cancel)?;
                        self.note_bulk_result(false);
                    }
                }
            }
        }

        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            super::check_cancel(cancel)?;
            let stub = match prefetched.remove(id).flatten() {
                Some(stub) => stub,
                None => self.object_stub(id)?,
            };
            if stub.parent != parent {
                return Err("The reported parent changed. Scan the phone again.".into());
            }
            out.push(stub);
        }
        Ok(out)
    }

    pub fn children(&self, parent: &str, cancel: &AtomicBool) -> Result<Vec<Object>> {
        let ids = self.child_ids(parent, Some(cancel))?;
        let mut out = Vec::with_capacity(ids.len());
        self.scan_folder_ids(parent, &ids, cancel, |obj| {
            out.push(obj);
            Ok(())
        })?;
        Ok(out)
    }

    pub fn stream(&self, id: &str, thumbnail: bool) -> Result<DeviceStream> {
        let mut stream = None;
        let mut buffer_size = 0;
        let resource = if thumbnail {
            &WPD_RESOURCE_THUMBNAIL
        } else {
            &WPD_RESOURCE_DEFAULT
        };
        unsafe {
            self.resources
                .GetStream(
                    &HSTRING::from(id),
                    resource,
                    STGM_READ.0,
                    &mut buffer_size,
                    &mut stream,
                )
                .map_err(error)?;
        }
        stream
            .map(DeviceStream)
            .ok_or_else(|| "The phone returned no file stream.".into())
    }

    pub fn delete_file(&self, object: &Object) -> Result<()> {
        if object.folder || object.functional || object.protected || !object.deletable {
            return Err("This object cannot be removed by CleanDisk.".into());
        }
        unsafe {
            let values: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                    .map_err(error)?;
            values
                .SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from(&object.id))
                .map_err(error)?;
            let id = values.GetValue(&WPD_OBJECT_NAME).map_err(error)?;
            let ids: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(error)?;
            ids.Add(&id).map_err(error)?;
            let mut results: Option<IPortableDevicePropVariantCollection> = None;
            // The generated wrapper maps S_FALSE to Ok. A partial result must never be reported as success.
            let status = (Interface::vtable(&self.content).Delete)(
                self.content.as_raw(),
                PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32,
                ids.as_raw(),
                (&mut results as *mut Option<IPortableDevicePropVariantCollection>).cast(),
            );
            if status != S_OK {
                return Err(format!("The phone did not confirm deletion ({status:?})."));
            }
            let results = results.ok_or_else(|| {
                "The phone did not return a file-level deletion result.".to_string()
            })?;
            let mut result = PROPVARIANT::default();
            results
                .GetAt(0, std::ptr::from_mut(&mut result))
                .map_err(error)?;
            // WPD documents each result as VT_ERROR carrying an HRESULT.
            let raw = result.as_raw().Anonymous.Anonymous;
            if raw.vt != 10 || raw.Anonymous.scode != S_OK.0 {
                return Err("The phone did not confirm removal of the selected file.".into());
            }
            Ok(())
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = unsafe { self.device.Close() };
    }
}

pub(super) struct DeviceStream(IStream);

impl Read for DeviceStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        let len = buffer.len().min(u32::MAX as usize) as u32;
        unsafe {
            self.0
                .Read(buffer.as_mut_ptr().cast(), len, Some(&mut read))
                .ok()
        }
        .map_err(io::Error::other)?;
        if read > len {
            return Err(io::Error::other("Invalid length returned by the phone"));
        }
        Ok(read as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_id_collection_encodes_vt_lpwstr_not_bstr() {
        let _com = Com::init().unwrap();
        let ids = vec!["o100".to_string(), "o200".to_string()];
        let col = Device::build_id_collection(&ids).unwrap();
        let mut count = 0;
        unsafe { col.GetCount(std::ptr::from_mut(&mut count)).unwrap() };
        assert_eq!(count, 2);
        let mut pv = PROPVARIANT::default();
        unsafe { col.GetAt(0, std::ptr::from_mut(&mut pv)).unwrap() };
        let vt = unsafe { pv.as_raw().Anonymous.Anonymous.vt };
        assert_eq!(vt, 31, "WPD object ID collections must use VT_LPWSTR (31)");
    }
}
