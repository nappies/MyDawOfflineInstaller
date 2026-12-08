use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::payload::{discover_payload, open_payload_archive};
use crate::reaper::{
    detect_main_reaper_binary, inspect_portable_dir, is_reaper_running, is_root_or_unsafe_dir,
    portable_reaper_binary_path, run_silent_portable_reaper_install, InstallMode,
};

#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    pub mode: InstallMode,
    pub target_dir: String,
    pub reaper_installer_exe: Option<String>,
    pub override_payload_zip: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseStatus {
    InProgress,
    Done,
    Skipped,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallSummary {
    pub version: String,
    pub platform: String,
    pub mode: InstallMode,
    pub target_dir: String,
    pub plugin_path: String,
    pub config_path: String,
    pub launch_reaper_path: Option<String>,
    pub created_portable_ini: bool,
    pub quarantine_cleared: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallEvent {
    PhaseUpdate {
        phase: String,
        status: PhaseStatus,
        detail: String,
    },
    Progress {
        percent: u8,
        message: String,
    },
    ReaperRunning {
        message: String,
    },
    Completed {
        summary: InstallSummary,
    },
    Failed {
        phase: String,
        message: String,
    },
}

fn copy_zip_entry_with_progress<R: Read, F: FnMut(u64, u64)>(
    reader: &mut R,
    dest: &Path,
    total_size: u64,
    mut on_chunk: F,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let tmp_path = dest.with_extension("mydaw_tmp");
    let mut out = File::create(&tmp_path).map_err(|e| {
        format!(
            "Cannot write to {} ({e}). Check folder permissions.",
            tmp_path.display()
        )
    })?;

    let mut buf = [0u8; 64 * 1024];
    let mut written: u64 = 0;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Failed reading payload stream: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Failed writing to {}: {e}", tmp_path.display()))?;
        written += n as u64;
        on_chunk(written, total_size);
    }

    out.flush()
        .map_err(|e| format!("Failed flushing {}: {e}", tmp_path.display()))?;
    drop(out);

    // On Windows, fs::rename fails if destination already exists; remove first.
    if dest.exists() {
        fs::remove_file(dest).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "Cannot overwrite {} ({e}). Make sure REAPER is completely closed.",
                dest.display()
            )
        })?;
    }

    fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed moving file into {}: {e}", dest.display())
    })?;

    Ok(())
}

fn clear_macos_quarantine(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

pub fn run_installation<F: FnMut(InstallEvent)>(
    req: &InstallRequest,
    exe_path: &Path,
    check_running_process: bool,
    mut emit: F,
) -> Result<InstallSummary, String> {
    let target_dir = PathBuf::from(req.target_dir.trim());
    if target_dir.as_os_str().is_empty() {
        let msg = "Target REAPER directory is empty.".to_string();
        emit(InstallEvent::Failed {
            phase: "payload".to_string(),
            message: msg.clone(),
        });
        return Err(msg);
    }

    // Strict clean-folder / root guard before touching the filesystem
    if is_root_or_unsafe_dir(&target_dir) {
        let msg = format!(
            "Refusing to install into root or system folder: {}. Please select a clean subfolder.",
            target_dir.display()
        );
        emit(InstallEvent::PhaseUpdate {
            phase: "payload".to_string(),
            status: PhaseStatus::Error,
            detail: "Unsafe target folder".to_string(),
        });
        emit(InstallEvent::Failed {
            phase: "payload".to_string(),
            message: msg.clone(),
        });
        return Err(msg);
    }

    if req.mode == InstallMode::Portable {
        let insp = inspect_portable_dir(&target_dir);
        if !insp.is_clean_target {
            let msg = insp.block_reason.unwrap_or_else(|| {
                format!(
                    "Target folder {} is not empty. Portable installation requires a clean empty folder.",
                    target_dir.display()
                )
            });
            emit(InstallEvent::PhaseUpdate {
                phase: "payload".to_string(),
                status: PhaseStatus::Error,
                detail: "Folder is not empty".to_string(),
            });
            emit(InstallEvent::Failed {
                phase: "payload".to_string(),
                message: msg.clone(),
            });
            return Err(msg);
        }
    }

    // Phase 1: Verify offline payload
    emit(InstallEvent::PhaseUpdate {
        phase: "payload".to_string(),
        status: PhaseStatus::InProgress,
        detail: "Reading embedded offline package...".to_string(),
    });
    emit(InstallEvent::Progress {
        percent: 5,
        message: "Verifying offline payload...".to_string(),
    });

    let override_zip = req
        .override_payload_zip
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(Path::new);

    let payload = match discover_payload(exe_path, override_zip) {
        Ok(p) => p,
        Err(e) => {
            emit(InstallEvent::PhaseUpdate {
                phase: "payload".to_string(),
                status: PhaseStatus::Error,
                detail: e.clone(),
            });
            emit(InstallEvent::Failed {
                phase: "payload".to_string(),
                message: e.clone(),
            });
            return Err(e);
        }
    };

    emit(InstallEvent::PhaseUpdate {
        phase: "payload".to_string(),
        status: PhaseStatus::Done,
        detail: format!(
            "{} + {}",
            payload.meta.plugin_file, payload.meta.config_zip
        ),
    });
    emit(InstallEvent::Progress {
        percent: 15,
        message: "Payload verified.".to_string(),
    });

    // Phase 2: Check REAPER is not running
    emit(InstallEvent::PhaseUpdate {
        phase: "reaper_check".to_string(),
        status: PhaseStatus::InProgress,
        detail: "Checking running processes...".to_string(),
    });

    if check_running_process && is_reaper_running() {
        let msg = "REAPER is currently running. Please close REAPER and click Retry so the extension binary can be updated safely.".to_string();
        emit(InstallEvent::PhaseUpdate {
            phase: "reaper_check".to_string(),
            status: PhaseStatus::Error,
            detail: "REAPER is running".to_string(),
        });
        emit(InstallEvent::ReaperRunning {
            message: msg.clone(),
        });
        return Err(msg);
    }

    emit(InstallEvent::PhaseUpdate {
        phase: "reaper_check".to_string(),
        status: PhaseStatus::Done,
        detail: "REAPER is not running".to_string(),
    });
    emit(InstallEvent::Progress {
        percent: 25,
        message: "Ready to install files...".to_string(),
    });

    // Phase 3: Optional silent Portable REAPER install (Windows .exe / macOS .dmg or .app)
    let reaper_installer = req
        .reaper_installer_exe
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(Path::new);

    if req.mode == InstallMode::Portable && reaper_installer.is_some() {
        let installer_exe = reaper_installer.unwrap();
        emit(InstallEvent::PhaseUpdate {
            phase: "portable_reaper".to_string(),
            status: PhaseStatus::InProgress,
            detail: format!(
                "Installing from {}...",
                installer_exe
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
        });
        emit(InstallEvent::Progress {
            percent: 32,
            message: "Installing Portable REAPER...".to_string(),
        });

        if let Err(e) = run_silent_portable_reaper_install(installer_exe, &target_dir) {
            emit(InstallEvent::PhaseUpdate {
                phase: "portable_reaper".to_string(),
                status: PhaseStatus::Error,
                detail: e.clone(),
            });
            emit(InstallEvent::Failed {
                phase: "portable_reaper".to_string(),
                message: e.clone(),
            });
            return Err(e);
        }

        emit(InstallEvent::PhaseUpdate {
            phase: "portable_reaper".to_string(),
            status: PhaseStatus::Done,
            detail: "Portable REAPER installed".to_string(),
        });
    } else {
        emit(InstallEvent::PhaseUpdate {
            phase: "portable_reaper".to_string(),
            status: PhaseStatus::Skipped,
            detail: "Not needed".to_string(),
        });
    }

    emit(InstallEvent::Progress {
        percent: 45,
        message: "Preparing target directories...".to_string(),
    });

    if let Err(e) = fs::create_dir_all(&target_dir) {
        let msg = format!(
            "Failed to create target directory {}: {e}",
            target_dir.display()
        );
        emit(InstallEvent::PhaseUpdate {
            phase: "plugin".to_string(),
            status: PhaseStatus::Error,
            detail: msg.clone(),
        });
        emit(InstallEvent::Failed {
            phase: "plugin".to_string(),
            message: msg.clone(),
        });
        return Err(msg);
    }

    let mut archive = match open_payload_archive(&payload.source) {
        Ok(a) => a,
        Err(e) => {
            emit(InstallEvent::Failed {
                phase: "plugin".to_string(),
                message: e.clone(),
            });
            return Err(e);
        }
    };

    // Phase 4: Copy extension binary -> <TargetDir>/UserPlugins/<plugin_file>
    let plugin_dest = target_dir
        .join("UserPlugins")
        .join(&payload.meta.plugin_file);
    emit(InstallEvent::PhaseUpdate {
        phase: "plugin".to_string(),
        status: PhaseStatus::InProgress,
        detail: format!("UserPlugins/{}", payload.meta.plugin_file),
    });
    emit(InstallEvent::Progress {
        percent: 50,
        message: format!("Installing {}...", payload.meta.plugin_file),
    });

    {
        let mut entry = match archive.by_name(&payload.plugin_entry) {
            Ok(e) => e,
            Err(e) => {
                let msg = format!("Missing plugin entry {}: {e}", payload.plugin_entry);
                emit(InstallEvent::PhaseUpdate {
                    phase: "plugin".to_string(),
                    status: PhaseStatus::Error,
                    detail: msg.clone(),
                });
                emit(InstallEvent::Failed {
                    phase: "plugin".to_string(),
                    message: msg.clone(),
                });
                return Err(msg);
            }
        };

        let mut last_pct = 50u8;
        let res = copy_zip_entry_with_progress(
            &mut entry,
            &plugin_dest,
            payload.plugin_size,
            |written, total| {
                if total > 0 {
                    let pct = 50 + ((written * 22) / total).min(22) as u8;
                    if pct > last_pct {
                        last_pct = pct;
                        emit(InstallEvent::Progress {
                            percent: pct,
                            message: format!("Installing {}...", payload.meta.plugin_file),
                        });
                    }
                }
            },
        );
        if let Err(e) = res {
            emit(InstallEvent::PhaseUpdate {
                phase: "plugin".to_string(),
                status: PhaseStatus::Error,
                detail: e.clone(),
            });
            emit(InstallEvent::Failed {
                phase: "plugin".to_string(),
                message: e.clone(),
            });
            return Err(e);
        }
    }

    emit(InstallEvent::PhaseUpdate {
        phase: "plugin".to_string(),
        status: PhaseStatus::Done,
        detail: format!("UserPlugins/{}", payload.meta.plugin_file),
    });

    // Phase 5: Copy config archive -> <TargetDir>/Data/MyDaw/<config_zip>
    let config_dest = target_dir
        .join("Data")
        .join("MyDaw")
        .join(&payload.meta.config_zip);
    emit(InstallEvent::PhaseUpdate {
        phase: "config".to_string(),
        status: PhaseStatus::InProgress,
        detail: format!("Data/MyDaw/{}", payload.meta.config_zip),
    });
    emit(InstallEvent::Progress {
        percent: 74,
        message: format!("Installing {}...", payload.meta.config_zip),
    });

    {
        let mut entry = match archive.by_name(&payload.config_entry) {
            Ok(e) => e,
            Err(e) => {
                let msg = format!("Missing config entry {}: {e}", payload.config_entry);
                emit(InstallEvent::PhaseUpdate {
                    phase: "config".to_string(),
                    status: PhaseStatus::Error,
                    detail: msg.clone(),
                });
                emit(InstallEvent::Failed {
                    phase: "config".to_string(),
                    message: msg.clone(),
                });
                return Err(msg);
            }
        };

        let mut last_pct = 74u8;
        let res = copy_zip_entry_with_progress(
            &mut entry,
            &config_dest,
            payload.config_size,
            |written, total| {
                if total > 0 {
                    let pct = 74 + ((written * 20) / total).min(20) as u8;
                    if pct > last_pct {
                        last_pct = pct;
                        emit(InstallEvent::Progress {
                            percent: pct,
                            message: format!("Installing {}...", payload.meta.config_zip),
                        });
                    }
                }
            },
        );
        if let Err(e) = res {
            emit(InstallEvent::PhaseUpdate {
                phase: "config".to_string(),
                status: PhaseStatus::Error,
                detail: e.clone(),
            });
            emit(InstallEvent::Failed {
                phase: "config".to_string(),
                message: e.clone(),
            });
            return Err(e);
        }
    }

    emit(InstallEvent::PhaseUpdate {
        phase: "config".to_string(),
        status: PhaseStatus::Done,
        detail: format!("Data/MyDaw/{}", payload.meta.config_zip),
    });

    // Phase 6: Finalize (create portable reaper.ini if absent + macOS xattr quarantine removal)
    emit(InstallEvent::PhaseUpdate {
        phase: "finalize".to_string(),
        status: PhaseStatus::InProgress,
        detail: "Finalizing installation...".to_string(),
    });
    emit(InstallEvent::Progress {
        percent: 96,
        message: "Finalizing setup...".to_string(),
    });

    let mut created_portable_ini = false;
    if req.mode == InstallMode::Portable {
        let ini_path = target_dir.join("reaper.ini");
        if !ini_path.exists() {
            File::create(&ini_path).map_err(|e| {
                let msg = format!("Failed to create portable reaper.ini: {e}");
                emit(InstallEvent::PhaseUpdate {
                    phase: "finalize".to_string(),
                    status: PhaseStatus::Error,
                    detail: msg.clone(),
                });
                emit(InstallEvent::Failed {
                    phase: "finalize".to_string(),
                    message: msg.clone(),
                });
                msg
            })?;
            created_portable_ini = true;
        }
    }

    let quarantine_cleared = clear_macos_quarantine(&plugin_dest);

    let finalize_detail = match (created_portable_ini, quarantine_cleared) {
        (true, true) => "Created reaper.ini & cleared macOS quarantine".to_string(),
        (true, false) => "Created portable reaper.ini".to_string(),
        (false, true) => "Cleared macOS Gatekeeper quarantine".to_string(),
        (false, false) => "Ready to launch REAPER".to_string(),
    };

    emit(InstallEvent::PhaseUpdate {
        phase: "finalize".to_string(),
        status: PhaseStatus::Done,
        detail: finalize_detail,
    });
    emit(InstallEvent::Progress {
        percent: 100,
        message: "Installation complete!".to_string(),
    });

    let launch_reaper_path = match req.mode {
        InstallMode::Portable => {
            let bin = portable_reaper_binary_path(&target_dir);
            if bin.exists() {
                Some(bin.display().to_string())
            } else {
                None
            }
        }
        InstallMode::Main => detect_main_reaper_binary().map(|p| p.display().to_string()),
    };

    let summary = InstallSummary {
        version: payload.meta.version,
        platform: payload.meta.platform,
        mode: req.mode,
        target_dir: target_dir.display().to_string(),
        plugin_path: plugin_dest.display().to_string(),
        config_path: config_dest.display().to_string(),
        launch_reaper_path,
        created_portable_ini,
        quarantine_cleared,
    };

    emit(InstallEvent::Completed {
        summary: summary.clone(),
    });

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::tests::{build_test_payload_zip, write_stamped_stub};
    use tempfile::tempdir;

    #[test]
    fn installs_portable_from_stamped_trailer_into_temp_dir() {
        let work = tempdir().unwrap();
        let exe = work.path().join("MyDaw_Offline_Setup_win64.exe");
        let target = work.path().join("PortableTarget");

        let zip_bytes = build_test_payload_zip(true);
        write_stamped_stub(&exe, &zip_bytes);

        let req = InstallRequest {
            mode: InstallMode::Portable,
            target_dir: target.display().to_string(),
            reaper_installer_exe: None,
            override_payload_zip: None,
        };

        let mut events = Vec::new();
        let summary = run_installation(&req, &exe, false, |ev| events.push(ev))
            .expect("installation should succeed");

        assert_eq!(summary.version, "3.0.0");
        assert!(summary.created_portable_ini);
        assert!(target.join("reaper.ini").is_file());
        assert_eq!(
            fs::read(target.join("UserPlugins").join("reaper_MyDaw_x64.dll")).unwrap(),
            b"FAKE_DLL_BINARY_CONTENT_12345"
        );
        assert_eq!(
            fs::read(
                target
                    .join("Data")
                    .join("MyDaw")
                    .join("mydaw_config_win64.zip")
            )
            .unwrap(),
            b"PK_FAKE_CONFIG_ZIP_CONTENT_67890"
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, InstallEvent::Completed { .. })));
    }

    #[test]
    fn rejects_non_empty_portable_folder() {
        let work = tempdir().unwrap();
        let exe = work.path().join("MyDaw_Offline_Setup_win64.exe");
        let dirty_target = work.path().join("DirtyFolder");
        fs::create_dir_all(&dirty_target).unwrap();
        fs::write(dirty_target.join("some_user_file.txt"), b"keep me").unwrap();

        let zip_bytes = build_test_payload_zip(true);
        write_stamped_stub(&exe, &zip_bytes);

        let req = InstallRequest {
            mode: InstallMode::Portable,
            target_dir: dirty_target.display().to_string(),
            reaper_installer_exe: None,
            override_payload_zip: None,
        };

        let result = run_installation(&req, &exe, false, |_| {});
        assert!(result.is_err());
        assert!(!dirty_target.join("UserPlugins").exists());
        assert!(!dirty_target.join("Data").exists());
    }

    #[test]
    fn rejects_root_directory_install() {
        let work = tempdir().unwrap();
        let exe = work.path().join("MyDaw_Offline_Setup_win64.exe");
        let zip_bytes = build_test_payload_zip(true);
        write_stamped_stub(&exe, &zip_bytes);

        #[cfg(target_os = "windows")]
        let root_str = r"C:\".to_string();
        #[cfg(not(target_os = "windows"))]
        let root_str = "/".to_string();

        let req = InstallRequest {
            mode: InstallMode::Portable,
            target_dir: root_str,
            reaper_installer_exe: None,
            override_payload_zip: None,
        };

        assert!(run_installation(&req, &exe, false, |_| {}).is_err());
    }

    #[test]
    fn installs_main_mode_without_creating_portable_ini() {
        let work = tempdir().unwrap();
        let exe = work.path().join("MyDaw_Offline_Setup_win64.exe");
        let main_res = work.path().join("AppDataReaper");

        let zip_bytes = build_test_payload_zip(true);
        write_stamped_stub(&exe, &zip_bytes);

        let req = InstallRequest {
            mode: InstallMode::Main,
            target_dir: main_res.display().to_string(),
            reaper_installer_exe: None,
            override_payload_zip: None,
        };

        let summary = run_installation(&req, &exe, false, |_| {}).expect("main install succeeds");
        assert!(!summary.created_portable_ini);
        assert!(!main_res.join("reaper.ini").exists());
        assert!(main_res
            .join("UserPlugins")
            .join("reaper_MyDaw_x64.dll")
            .is_file());
        assert!(main_res
            .join("Data")
            .join("MyDaw")
            .join("mydaw_config_win64.zip")
            .is_file());
    }
}
