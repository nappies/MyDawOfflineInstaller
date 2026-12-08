use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::payload::current_platform_id;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InstallMode {
    Portable,
    Main,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortableStatus {
    EmptyOrNew,
    UnsafeRoot,
    NotEmpty,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortableInspection {
    pub path: String,
    pub status: PortableStatus,
    pub is_clean_target: bool,
    pub block_reason: Option<String>,
    pub suggested_subfolder: Option<String>,
    pub reaper_exe_path: Option<String>,
    pub has_reaper_ini: bool,
    pub has_existing_config: bool,
    pub dir_exists: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReaperEnvironment {
    pub platform: String,
    pub is_windows: bool,
    pub is_macos: bool,
    pub main_resource_dir: String,
    pub main_reaper_exe: Option<String>,
    pub main_reaper_detected: bool,
    pub main_has_existing_config: bool,
    pub default_portable_dir: String,
    pub detected_reaper_installer: Option<String>,
}

/// Returns the expected REAPER executable/app path inside a Portable installation directory.
pub fn portable_reaper_binary_path(dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        dir.join("REAPER.app")
    }
    #[cfg(not(target_os = "macos"))]
    {
        dir.join("reaper.exe")
    }
}

fn portable_reaper_exists_in(dir: &Path) -> Option<PathBuf> {
    let primary = portable_reaper_binary_path(dir);
    if primary.exists() {
        return Some(primary);
    }
    #[cfg(target_os = "macos")]
    {
        for name in ["REAPER64.app", "REAPER-ARM64.app"] {
            let p = dir.join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Checks if a REAPER resource directory already contains user configuration files.
pub fn has_existing_reaper_config(dir: &Path) -> bool {
    let markers = [
        "reaper.ini",
        "reaper-kb.ini",
        "reaper-menu.ini",
        "reaper-mouse.ini",
    ];
    markers.iter().any(|m| {
        let p = dir.join(m);
        p.is_file() && std::fs::metadata(&p).map(|md| md.len() > 0).unwrap_or(false)
    })
}

fn normalize_for_compare(path: &Path) -> String {
    let s = path.display().to_string();
    let trimmed = s.trim().trim_end_matches(['\\', '/']);
    #[cfg(target_os = "windows")]
    {
        trimmed.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        trimmed.to_string()
    }
}

/// Returns `true` if `dir` is a drive/filesystem root (e.g. `C:\`, `D:\`, `/`)
/// or a sensitive OS/user root directory (Desktop, Downloads, Documents, Program Files, Home, Windows, etc.).
pub fn is_root_or_unsafe_dir(dir: &Path) -> bool {
    if dir.as_os_str().is_empty() {
        return true;
    }

    // Any path with no parent or only Prefix/RootDir components (e.g. `C:\`, `D:\`, `/`, `C:`)
    let has_normal_component = dir
        .components()
        .any(|c| matches!(c, Component::Normal(_)));
    if !has_normal_component || dir.parent().is_none() {
        return true;
    }

    let norm = normalize_for_compare(dir);
    let home = user_home_dir();
    let mut forbidden = vec![
        home.clone(),
        home.join("Desktop"),
        home.join("Downloads"),
        home.join("Documents"),
    ];

    #[cfg(target_os = "windows")]
    {
        for env_key in ["SystemRoot", "WINDIR", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Some(val) = std::env::var_os(env_key) {
                forbidden.push(PathBuf::from(val));
            }
        }
        forbidden.push(PathBuf::from(r"C:\Windows"));
        forbidden.push(PathBuf::from(r"C:\Users"));
        forbidden.push(PathBuf::from(r"C:\Program Files"));
        forbidden.push(PathBuf::from(r"C:\Program Files (x86)"));
    }

    #[cfg(target_os = "macos")]
    {
        forbidden.push(PathBuf::from("/Applications"));
        forbidden.push(PathBuf::from("/Users"));
        forbidden.push(PathBuf::from("/System"));
        forbidden.push(PathBuf::from("/Library"));
        forbidden.push(home.join("Applications"));
        forbidden.push(home.join("Library"));
    }

    forbidden.iter().any(|f| normalize_for_compare(f) == norm)
}

/// Returns `Ok(true)` if `dir` does not exist yet or exists and has zero entries.
/// Returns `Ok(false)` if `dir` exists and contains any file or subdirectory.
pub fn is_dir_empty_or_nonexistent(dir: &Path) -> Result<bool, String> {
    if !dir.exists() {
        return Ok(true);
    }
    if !dir.is_dir() {
        return Err("Selected path is a file, not a folder.".to_string());
    }
    let mut entries = std::fs::read_dir(dir)
        .map_err(|e| format!("Cannot read folder {}: {e}", dir.display()))?;
    Ok(entries.next().is_none())
}

/// Suggests a clean non-existent subfolder named `ReaperMyDaw` (or `ReaperMyDaw_2`, ...) inside `base`.
pub fn suggest_clean_subfolder(base: &Path) -> PathBuf {
    let first = base.join("ReaperMyDaw");
    if !is_root_or_unsafe_dir(&first) && is_dir_empty_or_nonexistent(&first).unwrap_or(false) {
        return first;
    }
    for n in 2..=99 {
        let cand = base.join(format!("ReaperMyDaw_{n}"));
        if !is_root_or_unsafe_dir(&cand) && is_dir_empty_or_nonexistent(&cand).unwrap_or(false) {
            return cand;
        }
    }
    base.join("ReaperMyDaw_Clean")
}

/// Inspects a candidate Portable REAPER directory and verifies it is a clean/empty target folder.
pub fn inspect_portable_dir(dir: &Path) -> PortableInspection {
    let dir_exists = dir.is_dir();
    let has_reaper_ini = dir.join("reaper.ini").is_file();
    let reaper_exe = portable_reaper_exists_in(dir);
    let has_existing_config = has_existing_reaper_config(dir);

    if is_root_or_unsafe_dir(dir) {
        let suggested = if dir.as_os_str().is_empty() {
            suggest_clean_subfolder(&user_home_dir())
        } else {
            suggest_clean_subfolder(dir)
        };
        return PortableInspection {
            path: dir.display().to_string(),
            status: PortableStatus::UnsafeRoot,
            is_clean_target: false,
            block_reason: Some(
                "Installing directly into a drive root or system/user root folder is not allowed. Choose an empty subfolder instead."
                    .to_string(),
            ),
            suggested_subfolder: Some(suggested.display().to_string()),
            reaper_exe_path: reaper_exe.map(|p| p.display().to_string()),
            has_reaper_ini,
            has_existing_config,
            dir_exists,
        };
    }

    match is_dir_empty_or_nonexistent(dir) {
        Ok(true) => PortableInspection {
            path: dir.display().to_string(),
            status: PortableStatus::EmptyOrNew,
            is_clean_target: true,
            block_reason: None,
            suggested_subfolder: None,
            reaper_exe_path: None,
            has_reaper_ini: false,
            has_existing_config: false,
            dir_exists,
        },
        Ok(false) => {
            let suggested = suggest_clean_subfolder(dir);
            PortableInspection {
                path: dir.display().to_string(),
                status: PortableStatus::NotEmpty,
                is_clean_target: false,
                block_reason: Some(
                    "Selected folder is not empty. Portable installation requires a clean empty folder."
                        .to_string(),
                ),
                suggested_subfolder: Some(suggested.display().to_string()),
                reaper_exe_path: reaper_exe.map(|p| p.display().to_string()),
                has_reaper_ini,
                has_existing_config,
                dir_exists,
            }
        }
        Err(err) => PortableInspection {
            path: dir.display().to_string(),
            status: PortableStatus::NotEmpty,
            is_clean_target: false,
            block_reason: Some(err),
            suggested_subfolder: Some(suggest_clean_subfolder(&user_home_dir()).display().to_string()),
            reaper_exe_path: None,
            has_reaper_ini: false,
            has_existing_config: false,
            dir_exists,
        },
    }
}

pub fn user_home_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }
}

pub fn main_reaper_resource_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home_dir().join("AppData").join("Roaming"))
            .join("REAPER")
    }
    #[cfg(target_os = "macos")]
    {
        user_home_dir()
            .join("Library")
            .join("Application Support")
            .join("REAPER")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        user_home_dir().join(".config").join("REAPER")
    }
}

pub fn detect_main_reaper_binary() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            let pf = PathBuf::from(pf);
            candidates.push(pf.join("REAPER (x64)").join("reaper.exe"));
            candidates.push(pf.join("REAPER").join("reaper.exe"));
        }
        candidates.push(PathBuf::from(r"C:\Program Files\REAPER (x64)\reaper.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files\REAPER\reaper.exe"));
        if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(PathBuf::from(pf86).join("REAPER").join("reaper.exe"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("REAPER (x64)")
                    .join("reaper.exe"),
            );
        }
        candidates.into_iter().find(|p| p.is_file())
    }
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            PathBuf::from("/Applications/REAPER.app"),
            PathBuf::from("/Applications/REAPER64.app"),
            user_home_dir().join("Applications").join("REAPER.app"),
        ];
        candidates.into_iter().find(|p| p.exists())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_enclosing_bundle_parent(exe_path: &Path) -> Option<PathBuf> {
    // Inside `<dir>/MyDaw Offline Installer.app/Contents/MacOS/mydaw-offline-installer`
    // walk up to `<dir>` so sidecar `reaper*.dmg` next to the `.app` is found.
    let mut cur = exe_path.parent();
    for _ in 0..5 {
        let p = cur?;
        if p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("app"))
            .unwrap_or(false)
        {
            return p.parent().map(|pp| pp.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

pub fn detect_sidecar_reaper_installer(exe_path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut search_dirs = Vec::new();
        if let Some(dir) = exe_path.parent() {
            search_dirs.push(dir.to_path_buf());
        }
        let downloads = user_home_dir().join("Downloads");
        if downloads.is_dir() && !search_dirs.contains(&downloads) {
            search_dirs.push(downloads);
        }

        for dir in search_dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut matches: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    if !p.is_file() {
                        return false;
                    }
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    name.starts_with("reaper")
                        && name.contains("install")
                        && name.ends_with(".exe")
                })
                .collect();
            matches.sort();
            if let Some(found) = matches.pop() {
                return Some(found);
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let mut search_dirs = Vec::new();
        if let Some(app_parent) = macos_enclosing_bundle_parent(exe_path) {
            search_dirs.push(app_parent);
        }
        if let Some(dir) = exe_path.parent() {
            let p = dir.to_path_buf();
            if !search_dirs.contains(&p) {
                search_dirs.push(p);
            }
        }
        let downloads = user_home_dir().join("Downloads");
        if downloads.is_dir() && !search_dirs.contains(&downloads) {
            search_dirs.push(downloads);
        }

        for dir in search_dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut matches: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    if !p.is_file() {
                        return false;
                    }
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    name.starts_with("reaper") && name.ends_with(".dmg")
                })
                .collect();
            matches.sort_by(|a, b| {
                let score = |p: &Path| -> u8 {
                    let n = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if n.contains("universal") {
                        3
                    } else if cfg!(target_arch = "aarch64") && n.contains("arm64") {
                        2
                    } else if cfg!(target_arch = "x86_64") && (n.contains("x86_64") || n.contains("x64")) {
                        2
                    } else {
                        1
                    }
                };
                score(a)
                    .cmp(&score(b))
                    .then_with(|| a.file_name().cmp(&b.file_name()))
            });
            if let Some(found) = matches.pop() {
                return Some(found);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = exe_path;
        None
    }
}

pub fn detect_environment(exe_path: &Path) -> ReaperEnvironment {
    let main_dir = main_reaper_resource_dir();
    let main_exe = detect_main_reaper_binary();
    let main_has_config = has_existing_reaper_config(&main_dir);
    let main_detected = main_exe.is_some();

    let default_portable_dir = suggest_clean_subfolder(&user_home_dir())
        .display()
        .to_string();

    let detected_reaper_installer =
        detect_sidecar_reaper_installer(exe_path).map(|p| p.display().to_string());

    ReaperEnvironment {
        platform: current_platform_id().to_string(),
        is_windows: cfg!(target_os = "windows"),
        is_macos: cfg!(target_os = "macos"),
        main_resource_dir: main_dir.display().to_string(),
        main_reaper_exe: main_exe.map(|p| p.display().to_string()),
        main_reaper_detected: main_detected,
        main_has_existing_config: main_has_config,
        default_portable_dir,
        detected_reaper_installer,
    }
}

/// Returns `true` if a REAPER process is currently running.
pub fn is_reaper_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let output = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq reaper.exe", "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        if let Ok(out) = output {
            let stdout = String::from_utf8_lossy(&out.stdout).to_lowercase();
            return stdout.contains("\"reaper.exe\"");
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("pgrep")
            .args(["-x", "REAPER"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

/// Installs Portable REAPER into `target_dir`:
/// - Windows: runs the official NSIS `.exe` installer silently (`/S /PORTABLE /D=<target_dir>`).
/// - macOS: mounts official `reaper*.dmg` (accepting EULA headlessly) or copies a selected `REAPER.app`
///   into `<target_dir>/REAPER.app` via `ditto` and clears quarantine.
pub fn run_silent_portable_reaper_install(
    installer_exe: &Path,
    target_dir: &Path,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        if !installer_exe.is_file() {
            return Err(format!(
                "REAPER installer not found: {}",
                installer_exe.display()
            ));
        }
        std::fs::create_dir_all(target_dir).map_err(|e| {
            format!(
                "Failed to create target folder {}: {e}",
                target_dir.display()
            )
        })?;

        // NSIS requires `/D=<path>` to be the final argument WITHOUT quotes, even with spaces.
        let status = Command::new(installer_exe)
            .arg("/S")
            .arg("/PORTABLE")
            .raw_arg(format!("/D={}", target_dir.display()))
            .status()
            .map_err(|e| format!("Failed to run REAPER installer: {e}"))?;

        if !status.success() {
            return Err(format!(
                "REAPER silent installer exited with status: {status}"
            ));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if !installer_exe.exists() {
            return Err(format!(
                "REAPER installer not found: {}",
                installer_exe.display()
            ));
        }
        std::fs::create_dir_all(target_dir).map_err(|e| {
            format!(
                "Failed to create target folder {}: {e}",
                target_dir.display()
            )
        })?;

        let dest_app = target_dir.join("REAPER.app");

        let copy_app_bundle = |src_app: &Path| -> Result<(), String> {
            if dest_app.exists() {
                let _ = std::fs::remove_dir_all(&dest_app);
            }
            let out = Command::new("/usr/bin/ditto")
                .arg(src_app)
                .arg(&dest_app)
                .output()
                .map_err(|e| format!("Failed to run ditto to copy REAPER.app: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("Failed to copy REAPER.app ({}): {stderr}", out.status));
            }
            let _ = Command::new("/usr/bin/xattr")
                .args(["-dr", "com.apple.quarantine"])
                .arg(&dest_app)
                .output();
            Ok(())
        };

        let ext_lower = installer_exe
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .unwrap_or_default();

        if ext_lower == "app" && installer_exe.is_dir() {
            return copy_app_bundle(installer_exe);
        }

        if ext_lower != "dmg" {
            return Err(format!(
                "Unsupported macOS REAPER installer: {} (expected .dmg or REAPER.app)",
                installer_exe.display()
            ));
        }

        struct DmgCleanupGuard {
            mount_dir: PathBuf,
            work_dir: PathBuf,
            mounted: bool,
        }
        impl Drop for DmgCleanupGuard {
            fn drop(&mut self) {
                if self.mounted {
                    let _ = Command::new("/usr/bin/hdiutil")
                        .args(["detach", "-quiet", "-force"])
                        .arg(&self.mount_dir)
                        .output();
                }
                let _ = std::fs::remove_dir_all(&self.work_dir);
            }
        }

        let work_dir = std::env::temp_dir().join(format!(
            "mydaw_reaper_dmg_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&work_dir);
        let mount_dir = work_dir.join("mnt");
        std::fs::create_dir_all(&mount_dir)
            .map_err(|e| format!("Failed to create temporary DMG mount folder: {e}"))?;

        let mut guard = DmgCleanupGuard {
            mount_dir: mount_dir.clone(),
            work_dir: work_dir.clone(),
            mounted: false,
        };

        // 1. Primary attempt: mount DMG headlessly while auto-accepting Cockos SLA EULA.
        let attach_out = Command::new("/bin/sh")
            .args([
                "-c",
                "yes | PAGER=cat /usr/bin/hdiutil attach -nobrowse -readonly -noverify -mountpoint \"$1\" \"$2\"",
                "mydaw-dmg",
            ])
            .arg(&mount_dir)
            .arg(installer_exe)
            .output()
            .map_err(|e| format!("Failed to launch hdiutil attach: {e}"))?;

        if attach_out.status.success() {
            guard.mounted = true;
        } else {
            // 2. Fallback: convert SLA-wrapped DMG to plain UDTO .cdr image, then attach cleanly.
            let cdr_base = work_dir.join("reaper_converted");
            let conv_out = Command::new("/usr/bin/hdiutil")
                .args(["convert", "-quiet", "-format", "UDTO", "-o"])
                .arg(&cdr_base)
                .arg(installer_exe)
                .output()
                .map_err(|e| format!("Failed to run hdiutil convert: {e}"))?;
            if !conv_out.status.success() {
                let err1 = String::from_utf8_lossy(&attach_out.stderr);
                let err2 = String::from_utf8_lossy(&conv_out.stderr);
                return Err(format!(
                    "Failed to mount REAPER DMG: {err1} {err2}"
                ));
            }
            let cdr_path = work_dir.join("reaper_converted.cdr");
            let attach2 = Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-noverify", "-mountpoint"])
                .arg(&mount_dir)
                .arg(&cdr_path)
                .output()
                .map_err(|e| format!("Failed to attach converted REAPER image: {e}"))?;
            if !attach2.status.success() {
                let err2 = String::from_utf8_lossy(&attach2.stderr);
                return Err(format!("Failed to attach converted REAPER image: {err2}"));
            }
            guard.mounted = true;
        }

        // Locate REAPER.app inside mounted volume (root or 1 subdirectory deep).
        let find_reaper_app = |root: &Path| -> Option<PathBuf> {
            let candidates = ["REAPER.app", "REAPER64.app", "REAPER-ARM64.app"];
            for name in candidates {
                let p = root.join(name);
                if p.is_dir() {
                    return Some(p);
                }
            }
            if let Ok(entries) = std::fs::read_dir(root) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let fname = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if fname.starts_with("reaper") && fname.ends_with(".app") {
                        return Some(p);
                    }
                    for name in candidates {
                        let nested = p.join(name);
                        if nested.is_dir() {
                            return Some(nested);
                        }
                    }
                }
            }
            None
        };

        let src_app = find_reaper_app(&mount_dir).ok_or_else(|| {
            format!(
                "Could not find REAPER.app inside {}",
                installer_exe.display()
            )
        })?;

        copy_app_bundle(&src_app)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (installer_exe, target_dir);
        Err("Portable REAPER installation is only supported on Windows and macOS.".to_string())
    }
}

/// Launches the specified REAPER executable or macOS `.app` bundle.
pub fn launch_reaper(exe_or_app: &Path) -> Result<(), String> {
    if !exe_or_app.exists() {
        return Err(format!(
            "REAPER executable not found: {}",
            exe_or_app.display()
        ));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new(exe_or_app)
            .spawn()
            .map_err(|e| format!("Failed to launch REAPER: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-n")
            .arg(exe_or_app)
            .spawn()
            .map_err(|e| format!("Failed to launch REAPER.app: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Command::new(exe_or_app)
            .spawn()
            .map_err(|e| format!("Failed to launch REAPER: {e}"))?;
        Ok(())
    }
}

/// Opens a folder in the OS file manager.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return Err(format!("Folder does not exist: {}", dir.display()));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("Failed to open Explorer: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("Failed to open Finder: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn allows_empty_existing_and_nonexistent_folders() {
        let dir = tempdir().unwrap();
        let insp_empty = inspect_portable_dir(dir.path());
        assert_eq!(insp_empty.status, PortableStatus::EmptyOrNew);
        assert!(insp_empty.is_clean_target);
        assert!(insp_empty.block_reason.is_none());

        let new_sub = dir.path().join("FreshMyDaw");
        let insp_new = inspect_portable_dir(&new_sub);
        assert_eq!(insp_new.status, PortableStatus::EmptyOrNew);
        assert!(insp_new.is_clean_target);
    }

    #[test]
    fn blocks_non_empty_folder_and_suggests_clean_subfolder() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("existing_file.txt"), b"hello").unwrap();

        let insp = inspect_portable_dir(dir.path());
        assert_eq!(insp.status, PortableStatus::NotEmpty);
        assert!(!insp.is_clean_target);
        assert!(insp.block_reason.is_some());
        assert_eq!(
            insp.suggested_subfolder.as_deref(),
            Some(dir.path().join("ReaperMyDaw").to_str().unwrap())
        );
    }

    #[test]
    fn blocks_drive_and_filesystem_roots() {
        #[cfg(target_os = "windows")]
        let root = Path::new(r"C:\");
        #[cfg(not(target_os = "windows"))]
        let root = Path::new("/");

        let insp = inspect_portable_dir(root);
        assert_eq!(insp.status, PortableStatus::UnsafeRoot);
        assert!(!insp.is_clean_target);
        assert!(insp.block_reason.is_some());
        assert!(insp.suggested_subfolder.is_some());
    }
}
