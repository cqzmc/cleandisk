use super::load;
use cleandisk_core::duplicates::{scan_duplicates, DuplicateScanOptions};
use cleandisk_vault::{quarantine_paths_with_mode, rollback_session, VaultMode, VaultStore};
use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};

fn quotation(price: u32) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let sheet = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
      <row r="1"><c r="A1" t="inlineStr"><is><t>办公用品</t></is></c><c r="B1" t="inlineStr"><is><t>含税单价</t></is></c></row>
      <row r="2"><c r="A2" t="inlineStr"><is><t>会议白板</t></is></c><c r="B2"><v>{price}</v></c></row>
    </sheetData></worksheet>"#
    );
    for (name, text) in [
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
          <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
          <Default Extension="xml" ContentType="application/xml"/>
          <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
          <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
        </Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
        </Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
          <sheets><sheet name="报价" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
        </Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ] {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(text.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn create_documents(root: &Path) -> [PathBuf; 3] {
    fs::create_dir(root).unwrap();
    let files = [
        "微信附件/报价单.xlsx",
        "下载/报价单 (1).xlsx",
        "桌面/报价单-确认版.xlsx",
    ]
    .map(|name| root.join(name));
    for path in &files {
        fs::create_dir(path.parent().unwrap()).unwrap();
    }
    fs::write(&files[0], quotation(980)).unwrap();
    fs::copy(&files[0], &files[1]).unwrap();
    fs::write(&files[2], quotation(1280)).unwrap();
    files
}

#[test]
#[ignore = "Creates a new sample folder for manual usability trials"]
fn make_office_trial() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target")
        .join(format!("office-trial-{}", uuid::Uuid::new_v4()));
    create_documents(&root);
    println!("{}", root.display());
}

#[test]
fn compare_quarantine_reopen_restore_quotation() {
    let id = uuid::Uuid::new_v4().to_string();
    let root = std::env::temp_dir().join(format!("cd-quotes-{id}"));
    let [chat, copy, revised] = create_documents(&root);
    let scan = scan_duplicates(
        DuplicateScanOptions {
            root_paths: vec![root.display().to_string()],
            min_file_size: 1024,
            ..Default::default()
        },
        Arc::new(AtomicBool::new(false)),
        None,
    )
    .unwrap();
    assert_eq!(scan.groups.len(), 1);
    let files = &scan.groups[0].files;
    assert_eq!(files.len(), 2);
    for file in [&chat, &copy] {
        assert!(files.iter().any(|item| Path::new(&item.path) == file));
    }
    let price = |path: &Path| load(path, "xlsx").unwrap().cells.pop().unwrap();
    assert_eq!(price(&revised), "B2  1280");
    let db = root.join("test.db");
    let store = VaultStore::open(&db).unwrap();
    let report = quarantine_paths_with_mode(
        &store,
        &id,
        "synthetic",
        VaultMode::SameVolume,
        &root.join("vault"),
        72,
        &[("quote".into(), copy.clone(), copy.metadata().unwrap().len())],
    )
    .unwrap();
    assert_eq!(report.moved_items, 1);
    assert!(!copy.exists());
    drop(store);
    let reader = VaultStore::open_read_only(&db).unwrap();
    let item = reader.get_items(&id).unwrap().pop().unwrap();
    assert_eq!(price(Path::new(&item.vault_path)), "B2  980");
    drop(reader);
    let store = VaultStore::open(&db).unwrap();
    assert_eq!(rollback_session(&store, &id).unwrap().restored_items, 1);
    assert_eq!(fs::read(&copy).unwrap(), fs::read(&chat).unwrap());
    assert_eq!(price(&copy), "B2  980");
    assert_eq!(price(&revised), "B2  1280");
    drop(store);
    cleandisk_vault::safe_remove_tree_no_follow(&root).unwrap();
}
