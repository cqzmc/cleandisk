use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Read};
use std::ptr::null_mut;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Mutex};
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
const BULK_BATCH_SIZE: usize = 96;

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

type BulkObjects = HashMap<String, Option<Object>>;

#[implement(IPortableDevicePropertiesBulkCallback)]
struct BulkCallback {
    objects: Mutex<BulkObjects>,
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
        let Some(results) = results else {
            return Ok(());
        };
        if let Ok(mut objects) = self.objects.lock() {
            let mut count = 0;
            unsafe { results.GetCount(std::ptr::from_mut(&mut count))? };
            for index in 0..count {
                let values = unsafe { results.GetAt(index)? };
                let id = string(&values, &WPD_OBJECT_ID);
                let object = object_from_values(&id, &values).ok().filter(|entry| {
                    !entry.name.is_empty()
                        && !entry.parent.is_empty()
                        && (entry.folder || entry.functional || entry.size.is_some())
                });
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
    object_keys: IPortableDeviceKeyCollection,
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
            Ok(Self {
                device,
                content,
                properties,
                resources,
                bulk_enabled: Cell::new(true),
                object_keys,
                name,
                model,
                manufacturer,
            })
        }
    }

    pub fn internal_storage(&self) -> Result<Storage> {
        let mut storages = Vec::new();
        for id in self.child_ids("DEVICE")? {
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
        let keys: IPortableDeviceKeyCollection = unsafe {
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                .map_err(error)?
        };
        unsafe {
            keys.Add(&WPD_OBJECT_NAME).map_err(error)?;
            keys.Add(&WPD_OBJECT_ORIGINAL_FILE_NAME).map_err(error)?;
            keys.Add(&WPD_OBJECT_CONTENT_TYPE).map_err(error)?;
        }
        for id in self.child_ids(storage_id)? {
            let values = unsafe { self.properties.GetValues(&HSTRING::from(id), &keys) };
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

    fn child_ids(&self, parent: &str) -> Result<Vec<String>> {
        unsafe {
            let enumeration = self
                .content
                .EnumObjects(0, &HSTRING::from(parent), None::<&IPortableDeviceValues>)
                .map_err(error)?;
            let mut ids = Vec::new();
            loop {
                let mut batch = [PWSTR::null(); 64];
                let mut count = 0;
                let status = enumeration.Next(&mut batch, &mut count);
                let mut batch: Vec<_> = batch
                    .into_iter()
                    .map(take_string)
                    .filter(|id| !id.is_empty())
                    .collect();
                status.ok().map_err(error)?;
                if batch.len() != count as usize || ids.len() + batch.len() > MAX_CHILDREN {
                    return Err("Invalid or oversized device enumeration.".into());
                }
                ids.append(&mut batch);
                if count < 64 {
                    break;
                }
            }
            Ok(ids)
        }
    }

    pub fn object(&self, id: &str) -> Result<Object> {
        let values = unsafe {
            self.properties
                .GetValues(&HSTRING::from(id), &self.object_keys)
        }
        .map_err(error)?;
        object_from_values(id, &values)
    }

    fn bulk_objects(&self, ids: &[String], cancel: &AtomicBool) -> Result<BulkObjects> {
        let bulk = self
            .properties
            .cast::<IPortableDevicePropertiesBulk>()
            .map_err(error)?;
        let (result, receiver) = mpsc::sync_channel(1);
        let callback: IPortableDevicePropertiesBulkCallback = BulkCallback {
            objects: Mutex::default(),
            result,
        }
        .into();
        let context = unsafe {
            let targets: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(error)?;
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
            let context = bulk
                .QueueGetValuesByObjectList(&targets, &self.object_keys, &callback)
                .map_err(error)?;
            if let Err(failure) = bulk.Start(&context) {
                let _ = bulk.Cancel(&context);
                return Err(error(failure));
            }
            context
        };
        let started = Instant::now();
        loop {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok((status, objects)) => return status.ok().map(|_| objects).map_err(error),
                Err(mpsc::RecvTimeoutError::Timeout)
                    if started.elapsed() < Duration::from_secs(12)
                        && super::check_cancel(cancel).is_ok() =>
                {
                    continue
                }
                Err(_) => {
                    let _ = unsafe { bulk.Cancel(&context) };
                    return Err("Bulk WPD query did not complete.".into());
                }
            }
        }
    }

    pub fn children(&self, parent: &str) -> Result<Vec<Object>> {
        self.read_children(parent, None)
    }

    pub fn scan_children(
        &self,
        parent: &str,
        cancel: &AtomicBool,
        mut visit: impl FnMut(Object) -> Result<()>,
    ) -> Result<()> {
        let ids = self.child_ids(parent)?;
        for batch in ids.chunks(BULK_BATCH_SIZE) {
            super::check_cancel(cancel)?;
            let mut objects = if batch.len() >= 16 && self.bulk_enabled.get() {
                match self.bulk_objects(batch, cancel) {
                    Ok(results) if results.values().any(Option::is_some) => results,
                    _ => {
                        self.bulk_enabled.set(false);
                        HashMap::new()
                    }
                }
            } else {
                HashMap::new()
            };
            for id in batch {
                super::check_cancel(cancel)?;
                let object = match objects.remove(id).flatten() {
                    Some(object) => object,
                    None => self.object(id)?,
                };
                if object.parent != parent {
                    return Err("The reported parent changed. Scan the phone again.".into());
                }
                visit(object)?;
            }
        }
        Ok(())
    }

    fn read_children(&self, parent: &str, cancel: Option<&AtomicBool>) -> Result<Vec<Object>> {
        self.child_ids(parent)?
            .iter()
            .map(|id| {
                if let Some(cancel) = cancel {
                    super::check_cancel(cancel)?;
                }
                let object = self.object(id)?;
                if object.parent != parent {
                    return Err("The reported parent changed. Scan the phone again.".into());
                }
                Ok(object)
            })
            .collect()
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
