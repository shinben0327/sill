//! Puts Sill's icon (`Sill.ico`) and its name and version in the programs, so Explorer, the
//! Start menu, the taskbar and Task Manager show Sill. Only when building on Windows for MSVC
//! (Windows' own resource compiler); a check from Linux (scripts/windows-check.sh) goes without.

fn main() {
    println!("cargo:rerun-if-changed=Sill.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    // Without the icon (being remade by look.rs's `write_sill_ico`), the programs go without.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") && std::path::Path::new("Sill.ico").is_file() {
        resources();
    }
}

#[cfg(windows)]
fn resources() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let numbers: Vec<&str> = version.split(['.', '-', '+']).take(3).collect();
    let commas = format!("{},0", numbers.join(","));
    let icon = format!("{dir}\\Sill.ico").replace('\\', "\\\\");
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Sill"
      VALUE "FileDescription", "Sill"
      VALUE "FileVersion", "{version}"
      VALUE "ProductName", "Sill"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Apache-2.0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let path = std::path::Path::new(&out).join("sill.rc");
    std::fs::write(&path, rc).expect("writing sill.rc");
    embed_resource::compile(&path, embed_resource::NONE)
        .manifest_optional()
        .expect("compiling Sill's resources (Windows' resource compiler, rc.exe, from the Windows SDK)");
}
