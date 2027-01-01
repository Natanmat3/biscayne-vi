#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Cursor},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    time::{SystemTime, UNIX_EPOCH},
};

const PAYLOAD: &[u8] = include_bytes!(env!("BISCAYNE_EMBED_PATH"));
const EXPECTED_SHA256: &str = env!("BISCAYNE_EMBED_SHA256");
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
struct Options {
    dir: Option<PathBuf>,
    silent: bool,
    no_shortcuts: bool,
    verify_only: bool,
}

fn parse_args() -> Result<Options, String> {
    let mut opts = Options::default();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--silent" | "/S" | "/silent" => opts.silent = true,
            "--no-shortcuts" => opts.no_shortcuts = true,
            "--verify-only" => {
                opts.verify_only = true;
                opts.silent = true;
            }
            "--dir" => {
                let value = args
                    .next()
                    .ok_or_else(|| "Missing path after --dir".to_owned())?;
                opts.dir = Some(PathBuf::from(value));
            }
            other => {
                if let Some(rest) = other.strip_prefix("--dir=") {
                    opts.dir = Some(PathBuf::from(rest));
                } else {
                    return Err(format!("Unknown argument: {other}"));
                }
            }
        }
    }
    Ok(opts)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn default_install_dir() -> Result<PathBuf, String> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "Could not locate %LOCALAPPDATA%.".to_owned())?;
    Ok(local_app_data.join("VODKA"))
}

fn utc_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let s = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mo <= 2 { y + 1 } else { y };
    format!("{year:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}Z")
}

fn verify_payload() -> Result<usize, String> {
    if PAYLOAD.is_empty() {
        return Err("Installer was built without an embedded release payload.".to_owned());
    }
    if !EXPECTED_SHA256.is_empty() {
        let actual = sha256_hex(PAYLOAD);
        if !actual.eq_ignore_ascii_case(EXPECTED_SHA256) {
            return Err(format!(
                "Payload SHA-256 mismatch (corrupted installer download).\nExpected: {EXPECTED_SHA256}\nActual:   {actual}"
            ));
        }
    }
    let archive = zip::ZipArchive::new(Cursor::new(PAYLOAD))
        .map_err(|e| format!("Embedded archive is invalid: {e}"))?;
    Ok(archive.len())
}

fn backup_existing_binaries(install_dir: &Path) -> Result<Option<PathBuf>, String> {
    let binaries = ["vodka-continued.exe", "vodka-continued-launcher.exe"];
    let existing: Vec<PathBuf> = binaries
        .iter()
        .map(|name| install_dir.join(name))
        .filter(|p| p.is_file())
        .collect();
    if existing.is_empty() {
        return Ok(None);
    }
    let backup_dir = install_dir.join(format!("backup-before-biscayne-{}", utc_stamp()));
    fs::create_dir_all(&backup_dir)
        .map_err(|e| format!("Could not create backup folder {}: {e}", backup_dir.display()))?;
    for src in existing {
        let dst = backup_dir.join(src.file_name().unwrap());
        fs::copy(&src, &dst)
            .map_err(|e| format!("Could not back up {}: {e}", src.display()))?;
    }
    Ok(Some(backup_dir))
}

fn extract_payload(install_dir: &Path) -> Result<usize, String> {
    fs::create_dir_all(install_dir)
        .map_err(|e| format!("Could not create {}: {e}", install_dir.display()))?;
    let mut archive = zip::ZipArchive::new(Cursor::new(PAYLOAD))
        .map_err(|e| format!("Could not open embedded archive: {e}"))?;
    let mut extracted = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Could not read archive entry #{i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!(
                "Refusing unsafe archive path: {:?}",
                entry.name()
            ));
        };
        let target = install_dir.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Could not create folder {}: {e}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create parent {}: {e}", parent.display()))?;
        }
        let mut out = fs::File::create(&target).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) {
                format!(
                    "O arquivo {} esta em uso. Feche o jogo e o launcher antes de instalar.\n({e})",
                    target.display()
                )
            } else {
                format!("Could not write {}: {e}", target.display())
            }
        })?;
        io::copy(&mut entry, &mut out)
            .map_err(|e| format!("Could not extract {}: {e}", target.display()))?;
        extracted += 1;
    }
    Ok(extracted)
}

#[cfg(windows)]
mod win_ui {
    use std::path::{Path, PathBuf};
    use windows::{
        Win32::{
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, IPersistFile,
            },
            UI::{
                Shell::{
                    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT,
                    SHGetKnownFolderPath, ShellLink,
                },
                WindowsAndMessaging::{
                    IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_YESNO,
                    MessageBoxW, SW_SHOWNORMAL,
                },
            },
        },
        core::{HSTRING, Interface, GUID},
    };

    pub(crate) fn ask_yes_no(title: &str, body: &str) -> bool {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(body),
                &HSTRING::from(title),
                MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND,
            ) == IDYES
        }
    }

    pub(crate) fn show_error(title: &str, body: &str) {
        unsafe {
            let _ = MessageBoxW(
                None,
                &HSTRING::from(body),
                &HSTRING::from(title),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        unsafe {
            let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let text = raw.to_string().ok();
            CoTaskMemFree(Some(raw.as_ptr().cast()));
            text.map(PathBuf::from)
        }
    }

    fn write_shortcut(lnk_path: &Path, exe_path: &Path, description: &str) -> Result<(), String> {
        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|e| format!("COM init failed: {e}"))?;
        }
        let _guard = ComGuard;
        let dir = exe_path
            .parent()
            .ok_or_else(|| "Launcher path has no parent folder".to_owned())?;
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("ShellLink create failed: {e}"))?;
            link.SetPath(&HSTRING::from(exe_path))
                .map_err(|e| format!("SetPath failed: {e}"))?;
            link.SetWorkingDirectory(&HSTRING::from(dir))
                .map_err(|e| format!("SetWorkingDirectory failed: {e}"))?;
            link.SetIconLocation(&HSTRING::from(exe_path), 0)
                .map_err(|e| format!("SetIconLocation failed: {e}"))?;
            link.SetDescription(&HSTRING::from(description))
                .map_err(|e| format!("SetDescription failed: {e}"))?;
            link.SetShowCmd(SW_SHOWNORMAL)
                .map_err(|e| format!("SetShowCmd failed: {e}"))?;
            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("IPersistFile cast failed: {e}"))?;
            persist
                .Save(&HSTRING::from(lnk_path), true)
                .map_err(|e| format!("Save shortcut failed: {e}"))?;
        }
        Ok(())
    }

    pub(crate) fn create_shortcuts(launcher_exe: &Path) -> Vec<String> {
        let mut created = Vec::new();
        let desc = "Biscayne — Launcher Offline (Pass 24)";
        if let Some(desktop) = known_folder(&FOLDERID_Desktop) {
            let lnk = desktop.join("Biscayne.lnk");
            if write_shortcut(&lnk, launcher_exe, desc).is_ok() {
                created.push(lnk.display().to_string());
            }
        }
        if let Some(programs) = known_folder(&FOLDERID_Programs) {
            let lnk = programs.join("Biscayne.lnk");
            if write_shortcut(&lnk, launcher_exe, desc).is_ok() {
                created.push(lnk.display().to_string());
            }
        }
        created
    }
}

fn run() -> Result<(), String> {
    let opts = parse_args()?;
    let entry_count = verify_payload()?;
    if opts.verify_only {
        println!(
            "BISCAYNE_SETUP_OK version={VERSION} entries={entry_count} sha256={}",
            sha256_hex(PAYLOAD)
        );
        return Ok(());
    }

    let install_dir = match opts.dir {
        Some(dir) => dir,
        None => default_install_dir()?,
    };

    #[cfg(windows)]
    if !opts.silent {
        let prompt = format!(
            "Biscayne v{VERSION} (Instalador Offline — GPL-3.0)\n\n\
             Pasta de destino:\n{}\n\n\
             O que sera instalado:\n\
             • Launcher Biscayne (vodka-continued-launcher.exe)\n\
             • Runtime Pass 24 Classic Offline (vodka-continued.exe)\n\
             • Pacote de shaders open-source (shader-replace/)\n\
             • Licencas (GPL-3.0, CREDITS.md) e guia de logs (LOGGING.md)\n\n\
             Seus saves, settings.ini, runtimes e mods existentes serao preservados.\n\
             Executaveis anteriores serao salvos automaticamente em uma pasta de backup.\n\n\
             Deseja instalar o Biscayne agora?",
            install_dir.display()
        );
        if !win_ui::ask_yes_no("Instalar Biscayne", &prompt) {
            return Ok(());
        }
    }

    let backup = backup_existing_binaries(&install_dir)?;
    let extracted = extract_payload(&install_dir)?;
    let launcher_exe = install_dir.join("vodka-continued-launcher.exe");

    #[cfg(windows)]
    let shortcuts = if opts.no_shortcuts {
        Vec::new()
    } else {
        win_ui::create_shortcuts(&launcher_exe)
    };
    #[cfg(not(windows))]
    let shortcuts: Vec<String> = Vec::new();

    if opts.silent {
        println!(
            "BISCAYNE_INSTALL_OK dir={} extracted={} backup={} shortcuts={}",
            install_dir.display(),
            extracted,
            backup
                .as_ref()
                .map_or_else(|| "none".to_owned(), |p| p.display().to_string()),
            shortcuts.len()
        );
        return Ok(());
    }

    #[cfg(windows)]
    {
        let backup_note = match backup {
            Some(ref dir) => format!("\nBackup dos executaveis anteriores:\n{}\n", dir.display()),
            None => String::new(),
        };
        let shortcut_note = if shortcuts.is_empty() {
            String::new()
        } else {
            "\nAtalhos criados na Area de Trabalho e no Menu Iniciar.\n".to_owned()
        };
        let done = format!(
            "Biscayne v{VERSION} instalado com sucesso!\n\n\
             Pasta: {}\n\
             Arquivos instalados: {extracted}\
             {backup_note}{shortcut_note}\n\
             Deseja abrir o Biscayne agora?",
            install_dir.display()
        );
        if win_ui::ask_yes_no("Biscayne instalado", &done) && launcher_exe.is_file() {
            let _ = Command::new(&launcher_exe)
                .current_dir(&install_dir)
                .spawn();
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    let silent = env::args().any(|a| matches!(a.as_str(), "--silent" | "/S" | "/silent" | "--verify-only"));
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("BISCAYNE_INSTALL_ERROR: {err}");
            #[cfg(windows)]
            if !silent {
                win_ui::show_error("Erro ao instalar o Biscayne", &err);
            }
            ExitCode::from(1)
        }
    }
}
