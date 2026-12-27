fn main() {
    slint_build::compile("ui/main.slint").expect("compile Slint UI");
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=assets");

    #[cfg(target_os = "windows")]
    embed_windows_resources();
}

#[cfg(target_os = "windows")]
fn embed_windows_resources() {
    use std::process::Command;
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let rc_path = std::path::Path::new(&out_dir).join("app.rc");
    let obj_path = std::path::Path::new(&out_dir).join("app_resource.o");
    let ico_path = std::path::Path::new(&manifest_dir)
        .join("assets")
        .join("app.ico")
        .to_string_lossy()
        .replace('\\', "/");
    let manifest_path = std::path::Path::new(&manifest_dir)
        .join("assets")
        .join("app.manifest")
        .to_string_lossy()
        .replace('\\', "/");
    let rc_content = format!("1 ICON \"{ico_path}\"\n1 24 \"{manifest_path}\"\n");
    std::fs::write(&rc_path, rc_content).expect("write app.rc");

    // windres from MinGW binutils compiles resources into a COFF object.
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    let status = Command::new(&windres)
        .arg("--input-format=rc")
        .arg("--output-format=coff")
        .arg(&rc_path)
        .arg(&obj_path)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", obj_path.display());
        }
        other => {
            println!("cargo:warning=windres failed to embed icon/manifest: {other:?}");
        }
    }
}
