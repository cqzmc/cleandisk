use std::io::Read;
use std::path::Path;
use std::ptr::null;

use base64::Engine;
use serde::{Deserialize, Serialize};
use windows::core::{Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ, HPALETTE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IBindCtx, CLSCTX_INPROC_SERVER,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    IEnumIDList, ILClone, ILCombine, ILFindLastID, ILFree, ILRemoveLastID, IShellFolder,
    IShellItem, IShellItemImageFactory, SHBindToObject, SHCreateItemFromIDList,
    SHCreateItemFromParsingName, SHOpenFolderAndSelectItems, SHOpenWithDialog, SHParseDisplayName,
    ShellExecuteW, StrRetToStrW, OAIF_EXEC, OPENASINFO, SHCONTF_FOLDERS, SHCONTF_NONFOLDERS,
    SHGDNF, SHGDN_FORPARSING, SHGDN_INFOLDER, SHGDN_NORMAL, SIIGBF, SIIGBF_INCACHEONLY,
    SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::{message, Result};

pub(super) const THUMBNAIL_LIMIT: u64 = 2 * 1024 * 1024;
pub(super) const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;
pub(super) const PREVIEW_IMAGE_LIMIT: u64 = 32 * 1024 * 1024;
pub(super) const PREVIEW_MAX_EDGE: u32 = 1920;
const THUMB_MAX_EDGE: u32 = 360;
const VIDEO_THUMB_CACHE_EDGE: u32 = 540;
const VIDEO_PREVIEW_MAX_EDGE: u32 = 1280;
const THIS_PC_PARSING_NAME: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
const PNG_DATA_URL_PREFIX: &str = "data:image/png;base64,";

pub(super) fn png_to_data_url(bytes: &[u8]) -> String {
    format!(
        "{PNG_DATA_URL_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

pub(super) fn data_url_to_png(data_url: &str) -> Option<Vec<u8>> {
    let encoded = data_url.strip_prefix(PNG_DATA_URL_PREFIX)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    bytes.starts_with(b"\x89PNG").then_some(bytes)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(super) struct ImageSignature {
    pub hash: u64,
    pub rgb: [u16; 3],
    pub ratio: f64,
    #[serde(default)]
    pub sharpness: f32,
    #[serde(default)]
    pub luma_mean: f32,
    #[serde(default)]
    pub luma_std: f32,
}

impl ImageSignature {
    pub fn distance(self, other: Self) -> Option<u32> {
        let distance = (self.hash ^ other.hash).count_ones();
        let colors: u16 = self
            .rgb
            .into_iter()
            .zip(other.rgb)
            .map(|(a, b)| a.abs_diff(b))
            .sum();
        let aspect = self.ratio.max(other.ratio) / self.ratio.min(other.ratio);
        (distance <= 6 && colors <= 60 && aspect <= 1.18).then_some(distance)
    }
}

const QUALITY_GRID: u32 = 96;

fn compute_quality_metrics(pixels: &[u8], width: usize, height: usize) -> (f32, f32, f32) {
    let total = width * height;
    if total == 0 || pixels.len() < total * 4 {
        return (0.0, 0.0, 0.0);
    }
    let mut gray = Vec::with_capacity(total);
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    for px in pixels.chunks_exact(4).take(total) {
        let y = f64::from(luma(px));
        gray.push(y as f32);
        sum += y;
        sum_sq += y * y;
    }
    let n = total as f64;
    let mean = sum / n;
    let var = (sum_sq / n - mean * mean).max(0.0);
    let luma_std = var.sqrt() as f32;

    if width < 3 || height < 3 {
        return (0.0, mean as f32, luma_std);
    }
    let mut lap_sum = 0.0_f64;
    let mut lap_sq = 0.0_f64;
    let mut lap_count = 0.0_f64;
    for y in 1..(height - 1) {
        let row = y * width;
        for x in 1..(width - 1) {
            let c = f64::from(gray[row + x]);
            let lap = 4.0 * c
                - f64::from(gray[row + x - 1])
                - f64::from(gray[row + x + 1])
                - f64::from(gray[row - width + x])
                - f64::from(gray[row + width + x]);
            lap_sum += lap;
            lap_sq += lap * lap;
            lap_count += 1.0;
        }
    }
    let lap_mean = lap_sum / lap_count;
    let sharpness = (lap_sq / lap_count - lap_mean * lap_mean).max(0.0) as f32;
    (sharpness, mean as f32, luma_std)
}

pub(super) struct Imaging(IWICImagingFactory);

impl Imaging {
    pub fn new() -> Result<Self> {
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map(Self)
            .map_err(message)
    }

    pub fn thumbnail(&self, bytes: &[u8]) -> Result<String> {
        self.with_frame(bytes, |source| self.data_url(source, THUMB_MAX_EDGE, false))
    }

    pub fn preview_png(&self, bytes: &[u8], max_edge: u32) -> Result<Vec<u8>> {
        self.with_frame(bytes, |source| self.encode_png(source, max_edge, true))
    }

    pub fn image_dimensions(&self, bytes: &[u8]) -> Result<(u32, u32)> {
        self.with_frame(bytes, dimensions)
    }

    pub fn signature(&self, bytes: &[u8]) -> Result<ImageSignature> {
        self.with_frame(bytes, |source| {
            let (width, height) = dimensions(source)?;
            let pixels = self.pixels(source, 9, 8, false)?;
            let mut hash = 0;
            for row in pixels.chunks_exact(9 * 4) {
                for column in 0..8 {
                    let left = column * 4;
                    let right = left + 4;
                    hash = (hash << 1)
                        | u64::from(luma(&row[left..left + 4]) > luma(&row[right..right + 4]));
                }
            }
            let mut sum = [0_u16; 3];
            for pixel in pixels.chunks_exact(4) {
                for (sum, component) in sum.iter_mut().zip(pixel) {
                    *sum += u16::from(*component);
                }
            }
            let grid_w = width.clamp(16, QUALITY_GRID);
            let grid_h = height.clamp(16, QUALITY_GRID);
            let quality_pixels = self.pixels(source, grid_w, grid_h, false)?;
            let (sharpness, luma_mean, luma_std) =
                compute_quality_metrics(&quality_pixels, grid_w as usize, grid_h as usize);
            Ok(ImageSignature {
                hash,
                rgb: sum.map(|value| value / 72),
                ratio: f64::from(width) / f64::from(height),
                sharpness,
                luma_mean,
                luma_std,
            })
        })
    }

    pub fn video_thumbnail(&self, path: &Path, high_res: bool) -> Result<String> {
        unsafe {
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None::<&IBindCtx>)
                    .map_err(|err| format!("Opening the local video for its thumbnail: {err}"))?;
            let item: IShellItemImageFactory = item.cast().map_err(message)?;
            let target = if high_res {
                SIZE { cx: 1280, cy: 720 }
            } else {
                SIZE { cx: 640, cy: 360 }
            };
            let bitmap = item
                .GetImage(target, SIIGBF_THUMBNAILONLY)
                .map_err(|err| format!("Generating the Windows video thumbnail: {err}"))?;
            let source =
                self.0
                    .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let source = source.map_err(message)?;
            self.data_url(
                &source,
                if high_res {
                    VIDEO_PREVIEW_MAX_EDGE
                } else {
                    VIDEO_THUMB_CACHE_EDGE
                },
                high_res,
            )
        }
    }

    pub fn shell_cached_phone_thumbnail(
        &self,
        device_id: &str,
        storage_persistent: &str,
        folder_persistents: &[String],
        file_persistent: &str,
        parts: &[String],
    ) -> Option<String> {
        let folder_count = parts.len().saturating_sub(1);
        if storage_persistent.is_empty()
            || file_persistent.is_empty()
            || folder_persistents.len() != folder_count
            || folder_persistents.iter().any(|id| id.is_empty())
        {
            return None;
        }
        let mut file_path = format!("{THIS_PC_PARSING_NAME}\\{device_id}\\{storage_persistent}");
        for puid in folder_persistents {
            file_path.push('\\');
            file_path.push_str(puid);
        }
        file_path.push('\\');
        file_path.push_str(file_persistent);
        let pidl = parse_shell_pidl(&file_path).ok()?;
        unsafe {
            let item: IShellItemImageFactory = SHCreateItemFromIDList(pidl.as_ptr()).ok()?;
            let flags = SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_INCACHEONLY.0);
            let bitmap = item.GetImage(SIZE { cx: 360, cy: 240 }, flags).ok()?;
            let source =
                self.0
                    .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let source = source.ok()?;
            self.data_url(&source, THUMB_MAX_EDGE, false).ok()
        }
    }

    fn with_frame<T>(
        &self,
        bytes: &[u8],
        read: impl FnOnce(&IWICBitmapSource) -> Result<T>,
    ) -> Result<T> {
        unsafe {
            let stream = self.0.CreateStream().map_err(message)?;
            stream.InitializeFromMemory(bytes).map_err(message)?;
            let decoder = self
                .0
                .CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)
                .map_err(message)?;
            // Keep the input bytes, stream and decoder alive until decoding finishes.
            let frame = decoder.GetFrame(0).map_err(message)?;
            read(&frame)
        }
    }

    fn pixels(
        &self,
        source: &IWICBitmapSource,
        width: u32,
        height: u32,
        high_quality: bool,
    ) -> Result<Vec<u8>> {
        unsafe {
            let scaler = self.0.CreateBitmapScaler().map_err(message)?;
            let mode = if high_quality {
                WICBitmapInterpolationModeHighQualityCubic
            } else {
                WICBitmapInterpolationModeFant
            };
            scaler
                .Initialize(source, width, height, mode)
                .map_err(message)?;
            let converter = self.0.CreateFormatConverter().map_err(message)?;
            converter
                .Initialize(
                    &scaler,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None::<&IWICPalette>,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(message)?;
            let mut pixels = vec![0; (width * height * 4) as usize];
            converter
                .CopyPixels(null(), width * 4, &mut pixels)
                .map_err(message)?;
            Ok(pixels)
        }
    }

    fn encode_png(
        &self,
        source: &IWICBitmapSource,
        max_edge: u32,
        high_quality: bool,
    ) -> Result<Vec<u8>> {
        let (width, height) = dimensions(source)?;
        let scale = (f64::from(max_edge) / f64::from(width.max(height))).min(1.0);
        let width = (f64::from(width) * scale).round().max(1.0) as u32;
        let height = (f64::from(height) * scale).round().max(1.0) as u32;
        let mut pixels = self.pixels(source, width, height, high_quality)?;
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .map_err(message)?
            .write_image_data(&pixels)
            .map_err(message)?;
        Ok(bytes)
    }

    fn data_url(
        &self,
        source: &IWICBitmapSource,
        max_edge: u32,
        high_quality: bool,
    ) -> Result<String> {
        let bytes = self.encode_png(source, max_edge, high_quality)?;
        Ok(png_to_data_url(&bytes))
    }
}

fn dimensions(source: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut width, mut height) = (0, 0);
    unsafe { source.GetSize(&mut width, &mut height) }.map_err(message)?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 120_000_000 {
        return Err("The image dimensions exceed the preview limit.".into());
    }
    Ok((width, height))
}

fn luma(pixel: &[u8]) -> u16 {
    (u16::from(pixel[2]) * 77 + u16::from(pixel[1]) * 150 + u16::from(pixel[0]) * 29) >> 8
}

pub(super) fn read_bounded(reader: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(message)?;
    if bytes.is_empty() || bytes.len() as u64 > max {
        return Err("The media stream exceeds the preview limit or is empty.".into());
    }
    Ok(bytes)
}

pub(super) fn open_default(path: &Path, choose_app: bool) -> Result<()> {
    let path = HSTRING::from(path.as_os_str());
    if !choose_app
        && unsafe {
            ShellExecuteW(
                HWND::default(),
                windows::core::w!("open"),
                &path,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
            .0 as isize
                > 32
        }
    {
        return Ok(());
    }
    let open = OPENASINFO {
        pcszFile: PCWSTR(path.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC,
    };
    match unsafe { SHOpenWithDialog(HWND::default(), &open) } {
        Ok(()) => Ok(()),
        Err(error) if error.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() => {
            Ok(())
        }
        Err(error) => Err(message(error)),
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn from_raw(ptr: *mut ITEMIDLIST) -> Result<Self> {
        if ptr.is_null() {
            Err("Windows Shell returned an empty item identifier.".into())
        } else {
            Ok(Self(ptr))
        }
    }

    fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0.cast_const()
    }

    fn combine(&self, child: &Pidl) -> Result<Self> {
        Self::from_raw(unsafe { ILCombine(Some(self.as_ptr()), Some(child.as_ptr())) })
    }

    fn parent(&self) -> Result<Self> {
        let cloned = Self::from_raw(unsafe { ILClone(self.as_ptr()) })?;
        if !unsafe { ILRemoveLastID(Some(cloned.0)) }.as_bool() {
            return Err("Could not locate the parent Shell folder.".into());
        }
        Ok(cloned)
    }

    fn last_id(&self) -> *const ITEMIDLIST {
        unsafe { ILFindLastID(self.as_ptr()) }.cast_const()
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

fn parse_shell_pidl(parsing_name: &str) -> Result<Pidl> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        SHParseDisplayName(&HSTRING::from(parsing_name), None, &mut raw, 0, None)
            .map_err(message)?;
    }
    Pidl::from_raw(raw)
}

fn bind_shell_folder(pidl: &Pidl) -> Result<IShellFolder> {
    unsafe { SHBindToObject(None, pidl.as_ptr(), None) }.map_err(message)
}

fn child_shell_name(
    folder: &IShellFolder,
    child: *const ITEMIDLIST,
    flags: SHGDNF,
) -> Option<String> {
    let mut strret = STRRET::default();
    unsafe { folder.GetDisplayNameOf(child, flags, &mut strret) }.ok()?;
    let mut wide = PWSTR::null();
    unsafe { StrRetToStrW(&mut strret, Some(child), &mut wide) }.ok()?;
    if wide.is_null() {
        return None;
    }
    let text = unsafe { wide.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(wide.0.cast())) };
    text
}

fn parse_child_pidl(folder: &IShellFolder, name: &str) -> Option<Pidl> {
    let mut raw = std::ptr::null_mut();
    let mut attrs = 0_u32;
    unsafe {
        folder
            .ParseDisplayName(
                HWND::default(),
                None,
                &HSTRING::from(name),
                None,
                &mut raw,
                &mut attrs,
            )
            .ok()?;
    }
    Pidl::from_raw(raw).ok()
}

fn find_child_pidl(
    folder: &IShellFolder,
    target_name: Option<&str>,
    target_parsing: Option<&str>,
    want_folder: bool,
) -> Option<Pidl> {
    if let Some(name) = target_name.filter(|value| !value.is_empty()) {
        if let Some(pidl) = parse_child_pidl(folder, name) {
            return Some(pidl);
        }
    }
    if let Some(parsing) = target_parsing.filter(|value| !value.is_empty()) {
        if let Some(pidl) = parse_child_pidl(folder, parsing) {
            return Some(pidl);
        }
    }
    let flags = if want_folder {
        SHCONTF_FOLDERS.0 as u32
    } else {
        (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32
    };
    let mut enum_list: Option<IEnumIDList> = None;
    unsafe { folder.EnumObjects(HWND::default(), flags, &mut enum_list) }
        .ok()
        .ok()?;
    let enum_list = enum_list?;
    loop {
        let mut batch = [std::ptr::null_mut::<ITEMIDLIST>(); 1];
        let mut fetched = 0_u32;
        let hr = unsafe { enum_list.Next(&mut batch, Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 || batch[0].is_null() {
            break;
        }
        let candidate = Pidl(batch[0]);
        let parsing =
            child_shell_name(folder, candidate.as_ptr(), SHGDN_FORPARSING).unwrap_or_default();
        let in_folder =
            child_shell_name(folder, candidate.as_ptr(), SHGDN_INFOLDER).unwrap_or_default();
        let normal = child_shell_name(folder, candidate.as_ptr(), SHGDN_NORMAL).unwrap_or_default();
        let parsing_matches = target_parsing.is_some_and(|want| {
            !want.is_empty()
                && (parsing.eq_ignore_ascii_case(want)
                    || parsing
                        .rsplit('\\')
                        .next()
                        .is_some_and(|tail| tail.eq_ignore_ascii_case(want))
                    || parsing
                        .to_ascii_lowercase()
                        .contains(&want.to_ascii_lowercase()))
        });
        let name_matches = target_name.is_some_and(|want| {
            !want.is_empty()
                && (in_folder.eq_ignore_ascii_case(want) || normal.eq_ignore_ascii_case(want))
        });
        if parsing_matches || name_matches {
            return Some(candidate);
        }
    }
    None
}

fn find_single_storage_child(device_folder: &IShellFolder) -> Option<Pidl> {
    let mut enum_list: Option<IEnumIDList> = None;
    unsafe { device_folder.EnumObjects(HWND::default(), SHCONTF_FOLDERS.0 as u32, &mut enum_list) }
        .ok()
        .ok()?;
    let enum_list = enum_list?;
    let mut found = Vec::new();
    loop {
        let mut batch = [std::ptr::null_mut::<ITEMIDLIST>(); 1];
        let mut fetched = 0_u32;
        let hr = unsafe { enum_list.Next(&mut batch, Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 || batch[0].is_null() {
            break;
        }
        found.push(Pidl(batch[0]));
        if found.len() > 1 {
            return None;
        }
    }
    found.pop()
}

fn open_folder_or_select(parent: &Pidl, child: Option<&Pidl>) -> Result<()> {
    if let Some(child) = child {
        let selection = [child.last_id()];
        if unsafe { SHOpenFolderAndSelectItems(parent.as_ptr(), Some(&selection), 0) }.is_ok() {
            return Ok(());
        }
    }
    unsafe { SHOpenFolderAndSelectItems(parent.as_ptr(), None, 0) }.map_err(message)
}

pub(super) fn open_phone_location(
    device_id: &str,
    storage_persistent: &str,
    folder_persistents: &[String],
    file_persistent: &str,
    parts: &[String],
) -> Result<()> {
    let folder_names = if parts.is_empty() {
        &[][..]
    } else {
        &parts[..parts.len() - 1]
    };
    let file_name = parts.last().map(String::as_str);

    // Fast path: WPD Shell extension accepts ThisPC\<device_id>\<storage_puid>\<folder_puid>... directly.
    if !storage_persistent.is_empty()
        && folder_persistents.len() == folder_names.len()
        && folder_persistents.iter().all(|id| !id.is_empty())
    {
        let mut parent_path = format!("{THIS_PC_PARSING_NAME}\\{device_id}\\{storage_persistent}");
        for puid in folder_persistents {
            parent_path.push('\\');
            parent_path.push_str(puid);
        }
        if !file_persistent.is_empty() {
            let file_path = format!("{parent_path}\\{file_persistent}");
            if let Ok(file_pidl) = parse_shell_pidl(&file_path) {
                let parent_pidl = parse_shell_pidl(&parent_path).or_else(|_| file_pidl.parent())?;
                if open_folder_or_select(&parent_pidl, Some(&file_pidl)).is_ok() {
                    return Ok(());
                }
            }
        }
        if let Ok(parent_pidl) = parse_shell_pidl(&parent_path) {
            let child = bind_shell_folder(&parent_pidl).ok().and_then(|folder| {
                find_child_pidl(
                    &folder,
                    file_name,
                    (!file_persistent.is_empty()).then_some(file_persistent),
                    false,
                )
            });
            return open_folder_or_select(&parent_pidl, child.as_ref());
        }
    }

    // Fallback: walk This PC -> WPD device -> internal storage -> folder segments -> file.
    let device_pidl =
        parse_shell_pidl(&format!("{THIS_PC_PARSING_NAME}\\{device_id}")).or_else(|_| {
            let pc_pidl = parse_shell_pidl(THIS_PC_PARSING_NAME)?;
            let pc_folder = bind_shell_folder(&pc_pidl)?;
            let child = find_child_pidl(&pc_folder, None, Some(device_id), true)
                .ok_or_else(|| "Could not find the phone in This PC.".to_string())?;
            pc_pidl.combine(&child)
        })?;
    let device_folder = bind_shell_folder(&device_pidl)?;
    let storage_child = if !storage_persistent.is_empty() {
        find_child_pidl(&device_folder, None, Some(storage_persistent), true)
    } else {
        None
    }
    .or_else(|| find_single_storage_child(&device_folder))
    .ok_or_else(|| "Could not locate internal storage in Windows Explorer.".to_string())?;
    let mut current_pidl = device_pidl.combine(&storage_child)?;

    for (idx, segment) in folder_names.iter().enumerate() {
        let folder = bind_shell_folder(&current_pidl)?;
        let puid = folder_persistents
            .get(idx)
            .filter(|id| !id.is_empty())
            .map(String::as_str);
        let next = find_child_pidl(&folder, Some(segment), puid, true)
            .ok_or_else(|| format!("Could not locate phone folder '{segment}' in Explorer."))?;
        current_pidl = current_pidl.combine(&next)?;
    }

    let child = bind_shell_folder(&current_pidl).ok().and_then(|folder| {
        find_child_pidl(
            &folder,
            file_name,
            (!file_persistent.is_empty()).then_some(file_persistent),
            false,
        )
    });
    open_folder_or_select(&current_pidl, child.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(pixels: &[[u8; 3]]) -> Vec<u8> {
        let bytes: Vec<_> = pixels.iter().flatten().copied().collect();
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 16, 16);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&bytes)
            .unwrap();
        data
    }

    #[test]
    fn image_signature_groups_minor_variations_and_rejects_different_images() {
        let _com = crate::android::wpd::Com::init().unwrap();
        let imaging = Imaging::new().unwrap();
        let gradient: Vec<_> = (0..=255).map(|index| [20 + (index % 16) * 8; 3]).collect();
        let brighter: Vec<_> = gradient
            .iter()
            .map(|rgb| rgb.map(|value| value + 7))
            .collect();
        let inverted: Vec<_> = gradient
            .iter()
            .map(|rgb| rgb.map(|value| 255 - value))
            .collect();
        let original = sample_png(&gradient);
        let signature = imaging.signature(&original).unwrap();
        assert!(signature
            .distance(imaging.signature(&sample_png(&brighter)).unwrap())
            .is_some());
        assert!(signature
            .distance(imaging.signature(&sample_png(&inverted)).unwrap())
            .is_none());
        assert!(imaging
            .thumbnail(&original)
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert!(imaging
            .preview_png(&original, PREVIEW_MAX_EDGE)
            .unwrap()
            .starts_with(b"\x89PNG"));

        let dark_frame = sample_png(&vec![[6_u8, 6, 6]; 256]);
        let dark_sig = imaging.signature(&dark_frame).unwrap();
        assert!(dark_sig.luma_mean < 12.0 && dark_sig.luma_std < 2.0);
        assert!(dark_sig.sharpness < 1.0);

        let checker: Vec<_> = (0..256)
            .map(|i| {
                let x = i % 16;
                let y = i / 16;
                if (x + y) % 2 == 0 {
                    [235_u8, 235, 235]
                } else {
                    [20_u8, 20, 20]
                }
            })
            .collect();
        let sharp_sig = imaging.signature(&sample_png(&checker)).unwrap();
        assert!(sharp_sig.sharpness > 500.0);
    }

    #[test]
    #[ignore = "requires the Windows video thumbnail provider"]
    fn windows_video_thumbnail() {
        let _com = crate::android::wpd::Com::init_shell().unwrap();
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("docs")
            .join("assets")
            .join("CleanDisk-Promo-1080p.mp4");
        let image = Imaging::new()
            .unwrap()
            .video_thumbnail(&sample, true)
            .unwrap();
        assert!(image.starts_with("data:image/png;base64,"));
    }
}
