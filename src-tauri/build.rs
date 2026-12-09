fn main() {
    println!("cargo:rerun-if-changed=../rules");
    tauri_build::build()
}
