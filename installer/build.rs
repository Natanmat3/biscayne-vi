use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn find_rc_exe() -> Option<PathBuf> {
    if let Some(rc) = env::var_os("RC_EXE") {
        let p = PathBuf::from(rc);
        if p.is_file() {
            return Some(p);
        }
    }
    let pf86 = env::var_os("ProgramFiles(x86)").map(PathBuf::from)?;
    let kits = pf86.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(&kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for ver in versions {
        let candidate = ver.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn compile_windows_resources(out_dir: &Path, manifest_dir: &Path) {
    let icon = manifest_dir
        .join("..")
        .join("launcher")
        .join("src-tauri")
        .join("icons")
        .join("icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if !icon.is_file() {
        return;
    }
    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping installer icon resource");
        return;
    };
    let icon_escaped = icon
        .canonicalize()
        .unwrap_or(icon)
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");
    let rc_content = format!(
        r#"1 ICON "{icon_escaped}"
1 VERSIONINFO
FILEVERSION 1,0,0,0
PRODUCTVERSION 1,0,0,0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Natanmat3\0"
      VALUE "FileDescription", "Biscayne Offline Installer\0"
      VALUE "FileVersion", "1.0.0.0\0"
      VALUE "InternalName", "Biscayne-Setup\0"
      VALUE "LegalCopyright", "GNU GPL-3.0\0"
      VALUE "OriginalFilename", "Biscayne-Setup-v1.0.0-win64.exe\0"
      VALUE "ProductName", "Biscayne\0"
      VALUE "ProductVersion", "1.0.0\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );
    let rc_path = out_dir.join("biscayne-installer.rc");
    let res_path = out_dir.join("biscayne-installer.res");
    fs::write(&rc_path, rc_content).expect("write rc script");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("invoke rc.exe");
    assert!(status.success(), "rc.exe failed with status {status}");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn main() {
    println!("cargo:rerun-if-env-changed=BISCAYNE_PAYLOAD_ZIP");
    println!("cargo:rerun-if-env-changed=BISCAYNE_PAYLOAD_SHA256");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        compile_windows_resources(&out_dir, &manifest_dir);
    }

    let payload_path = match env::var("BISCAYNE_PAYLOAD_ZIP") {
        Ok(p) if !p.trim().is_empty() => {
            println!("cargo:rerun-if-changed={p}");
            PathBuf::from(p)
        }
        _ => {
            let dummy = out_dir.join("empty-payload.zip");
            if !dummy.exists() {
                fs::write(&dummy, b"").expect("write empty placeholder");
            }
            dummy
        }
    };
    let payload_sha = env::var("BISCAYNE_PAYLOAD_SHA256").unwrap_or_default();

    println!(
        "cargo:rustc-env=BISCAYNE_EMBED_PATH={}",
        payload_path.display()
    );
    println!("cargo:rustc-env=BISCAYNE_EMBED_SHA256={payload_sha}");
}
