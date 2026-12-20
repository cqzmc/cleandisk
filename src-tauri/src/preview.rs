//! Explicit, bounded previews. Never launch the shell or resolve workbook relationships.
use base64::Engine;
use cleandisk_core::{default_db_path, reparse::has_plain_cleanup_ancestry};
use serde::Serialize;
use std::{
    io::{Cursor, Read},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

const INPUT_LIMIT: u64 = 16 << 20;
const XML_LIMIT: u64 = 4 << 20;
const UNAVAILABLE: &str = "Preview unavailable";
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

// Only the native picker can add a document outside scan results. This grants
// preview access only. It never alters a scan, a duplicate pair or a clean plan.
#[tauri::command]
pub async fn choose_comparison_file(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        let owner = window.hwnd().map_err(|_| UNAVAILABLE)?.0 as isize;
        let path = tauri::async_runtime::spawn_blocking(move || pick_local_document(owner))
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE)?;
        if let Some(path) = &path {
            let mut allowed = state.preview_paths.lock().unwrap();
            if allowed.len() > 12_000 {
                allowed.clear();
            }
            allowed.insert(path.clone());
        }
        Ok(path)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state);
        Err(UNAVAILABLE.into())
    }
}

#[cfg(windows)]
fn pick_local_document(owner: isize) -> windows::core::Result<Option<String>> {
    use windows::{
        core::{w, HRESULT},
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_DONTADDTORECENT,
                FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NODEREFERENCELINKS,
                SIGDN_FILESYSPATH,
            },
        },
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() }
            }
        }
        let _guard = Guard;
        let picker: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        picker.SetOptions(
            picker.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_NODEREFERENCELINKS
                | FOS_DONTADDTORECENT
                | FOS_NOCHANGEDIR,
        )?;
        picker.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("XLSX, PDF, PNG, JPEG, WebP"),
            pszSpec: w!("*.xlsx;*.pdf;*.png;*.jpg;*.jpeg;*.webp"),
        }])?;
        if let Err(err) = picker.Show(HWND(owner as _)) {
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(err);
        }
        let raw = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let value = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(Some(value?))
    }
}

#[derive(Serialize)]
pub struct Preview {
    image: Option<String>,
    cells: Vec<String>,
    truncated: bool,
}

#[tauri::command]
pub async fn preview_office_file(
    state: tauri::State<'_, crate::AppState>,
    path: String,
    session_id: Option<String>,
    item_id: Option<i64>,
) -> Result<Preview, String> {
    if session_id.is_none()
        && !state.preview_paths.lock().unwrap().contains(&path)
        && !state.snapshots_cache.lock().unwrap().values().any(|s| {
            s.top_large_files
                .iter()
                .any(|f| f.path == path && !f.is_cloud_only)
        })
    {
        return Err(UNAVAILABLE.into());
    }
    if ACTIVE.fetch_add(1, Ordering::AcqRel) >= 2 {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
        return Err("Busy".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        struct Slot;
        impl Drop for Slot {
            fn drop(&mut self) {
                ACTIVE.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _slot = Slot;
        let file_path = if let Some(id) = session_id {
            let store = cleandisk_vault::VaultStore::open_read_only(&default_db_path())
                .map_err(|_| UNAVAILABLE)?;
            if !matches!(
                store.get_session(&id).map_err(|_| UNAVAILABLE)?.status,
                cleandisk_vault::VaultStatus::Active
            ) {
                return Err(UNAVAILABLE.to_string());
            }
            let item = store
                .get_items(&id)
                .map_err(|_| UNAVAILABLE)?
                .into_iter()
                .find(|i| {
                    Some(i.id) == item_id
                        && i.item_status == "quarantined"
                        && !i.is_dir
                        && i.orig_path == path
                })
                .ok_or(UNAVAILABLE)?;
            item.vault_path
        } else {
            if cleandisk_ops::retained::RetainedPaths::load(&default_db_path())?
                .overlaps(Path::new(&path))
                || cleandisk_core::is_system_protected_path(&path)
            {
                return Err(UNAVAILABLE.into());
            }
            path.clone()
        };
        let source = Path::new(&file_path);
        if !source.is_absolute()
            || cleandisk_core::is_network_path(&file_path)
            || !has_plain_cleanup_ancestry(source)
            || cleandisk_core::duplicates::protected_office_file(Path::new(&path))
        {
            return Err(UNAVAILABLE.into());
        }
        load(
            source,
            Path::new(&path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or(""),
        )
        .map_err(|_| UNAVAILABLE.to_string())
    })
    .await
    .map_err(|_| UNAVAILABLE.to_string())?
}

fn load(path: &Path, ext: &str) -> Result<Preview, ()> {
    let ext = ext.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "xlsx" | "pdf"
    ) {
        return Err(());
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
    if !meta.is_file() || meta.len() > INPUT_LIMIT || meta.is_symlink() {
        return Err(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        if meta.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x80000 | 0x400000) != 0 {
            return Err(());
        }
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).map_err(|_| ())?;
    let opened = file.metadata().map_err(|_| ())?;
    if !opened.is_file() || cleandisk_core::reparse::is_cleanup_reparse(&opened) {
        return Err(());
    }
    let mut bytes = Vec::new();
    file.take(INPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > INPUT_LIMIT {
        return Err(());
    }
    let mime = match ext.as_str() {
        "xlsx" => return workbook(&bytes),
        "jpg" | "jpeg" if bytes.starts_with(&[255, 216, 255]) => "jpeg",
        "png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "png",
        "webp" if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => "webp",
        #[cfg(windows)]
        "pdf" if bytes.starts_with(b"%PDF-") => {
            bytes = first_page(&bytes).map_err(|_| ())?;
            "png"
        }
        _ => return Err(()),
    };
    Ok(Preview {
        image: Some(format!(
            "data:image/{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )),
        cells: vec![],
        truncated: ext == "pdf",
    })
}

#[cfg(windows)]
fn first_page(bytes: &[u8]) -> windows::core::Result<Vec<u8>> {
    use windows::{
        Data::Pdf::{PdfDocument, PdfPageRenderOptions},
        Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
        Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    };
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    let _apartment = Apartment;
    let input = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&input.GetOutputStreamAt(0)?)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.get()?;
    writer.DetachStream()?;
    input.Seek(0)?;
    let doc = PdfDocument::LoadFromStreamAsync(&input)?.get()?;
    let page = doc.GetPage(0)?;
    let size = page.Size()?;
    let scale = 1280.0 / size.Width.max(size.Height).max(1.0);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth((size.Width * scale).clamp(1., 1280.) as u32)?;
    options.SetDestinationHeight((size.Height * scale).clamp(1., 1280.) as u32)?;
    let output = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&output, &options)?
        .get()?;
    let n = output.Size()?;
    if n == 0 || n > INPUT_LIMIT {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_FAIL,
        ));
    }
    let reader = DataReader::CreateDataReader(&output.GetInputStreamAt(0)?)?;
    reader.LoadAsync(n as u32)?.get()?;
    let mut png = vec![0; n as usize];
    reader.ReadBytes(&mut png)?;
    Ok(png)
}

fn workbook(bytes: &[u8]) -> Result<Preview, ()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| ())?;
    if zip.len() > 2048 || zip.file_names().any(|n| n.ends_with("vbaProject.bin")) {
        return Err(());
    }
    let mut read = |name: &str| -> Result<String, ()> {
        let file = zip.by_name(name).map_err(|_| ())?;
        if file.size() > XML_LIMIT {
            return Err(());
        }
        let mut xml = String::new();
        file.take(XML_LIMIT + 1)
            .read_to_string(&mut xml)
            .map_err(|_| ())?;
        if xml.len() as u64 > XML_LIMIT {
            return Err(());
        }
        Ok(xml)
    };
    let sheet = read("xl/worksheets/sheet1.xml")?;
    let shared = if sheet.contains("t=\"s\"") || sheet.contains("t='s'") {
        values(&read("xl/sharedStrings.xml")?, true, &[])?
    } else {
        vec![]
    };
    let mut cells = values(&sheet, false, &shared)?;
    if cells.is_empty() {
        return Err(());
    }
    let truncated = cells.len() > 32
        || zip
            .file_names()
            .filter(|p| p.starts_with("xl/worksheets/sheet"))
            .count()
            > 1;
    cells.truncate(32);
    Ok(Preview {
        image: None,
        cells,
        truncated,
    })
}

// Only literal text or cached values. Do not evaluate formulas or fetch external data.
fn values(xml: &str, strings: bool, shared: &[String]) -> Result<Vec<String>, ()> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let tag = if strings { "si" } else { "c" };
    let mut list = Vec::new();
    let (mut text, mut addr) = (String::new(), String::new());
    let (mut active, mut capture, mut index) = (false, false, false);
    let mut depth = 0usize;
    let mut worksheet = false;
    loop {
        match reader.read_event().map_err(|_| ())? {
            Event::Start(e) => {
                depth += 1;
                if depth > 64 {
                    return Err(());
                }
                let name = e.local_name();
                if depth == 1 {
                    worksheet = name.as_ref() == if strings { "sst" } else { "worksheet" };
                }
                if name.as_ref() == tag {
                    active = true;
                    text.clear();
                    addr.clear();
                    index = false;
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| ())?;
                        if attr.key.as_ref() == "r" {
                            addr = attr.value.to_string();
                        }
                        if attr.key.as_ref() == "t" {
                            index = attr.value.as_ref() == "s";
                        }
                    }
                }
                capture = active && matches!(name.as_ref(), "v" | "t");
            }
            Event::Text(t) if capture => text.push_str(t.as_ref()),
            Event::GeneralRef(r) if capture => {
                let entity = format!("&{};", r.as_ref());
                text.push_str(&quick_xml::escape::unescape(&entity).map_err(|_| ())?);
            }
            Event::End(e) => {
                depth = depth.checked_sub(1).ok_or(())?;
                capture = false;
                if e.local_name().as_ref() == tag {
                    active = false;
                    if strings {
                        if list.len() >= 65536 {
                            return Err(());
                        }
                        list.push(text.clone());
                    } else if !text.is_empty() && list.len() < 33 {
                        let value = if index {
                            shared
                                .get(text.parse::<usize>().map_err(|_| ())?)
                                .ok_or(())?
                        } else {
                            &text
                        };
                        if addr.len() > 16 || value.len() > 4096 {
                            return Err(());
                        }
                        list.push(format!("{addr}  {value}"));
                    }
                }
            }
            Event::DocType(_) => return Err(()),
            Event::Eof => break,
            _ => {}
        }
    }
    if !worksheet || depth != 0 {
        return Err(());
    }
    Ok(list)
}

#[cfg(test)]
mod office_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn xlsx(sheet: &str) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in [
            (
                "xl/sharedStrings.xml",
                "<sst><si><t>报价 &amp; 税</t></si></sst>",
            ),
            ("xl/worksheets/sheet1.xml", sheet),
        ] {
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn workbook_is_bounded_and_never_evaluates_formulas() {
        let cells = r#"<c r="A1" t="s"><v>0</v></c><c r="B2"><f>REMOTEDATA()</f><v>980</v></c>"#;
        let sheet = format!(
            "<worksheet><sheetData>{}</sheetData></worksheet>",
            cells.repeat(17)
        );
        let preview = workbook(&xlsx(&sheet)).unwrap();
        assert_eq!(&preview.cells[..2], &["A1  报价 & 税", "B2  980"]);
        assert!(preview.truncated && preview.cells.len() == 32);
        assert!(workbook(&xlsx("<worksheet><broken>")).is_err());
        assert!(workbook(&xlsx(&"x".repeat(XML_LIMIT as usize + 1))).is_err());
        assert!(workbook(b"not a zip").is_err());
    }

    #[test]
    #[cfg(windows)]
    fn renders_local_pdf_page_as_png() {
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut table = "xref\n0 4\n0000000000 65535 f \n".to_string();
        for (id, object) in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Resources << >> >>",
        ]
        .iter()
        .enumerate()
        {
            table.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", id + 1));
        }
        pdf.push_str(&format!(
            "{table}trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            pdf.len()
        ));
        assert!(first_page(pdf.as_bytes()).unwrap().starts_with(b"\x89PNG"));
        assert!(first_page(b"%PDF-invalid").is_err());
    }
}
