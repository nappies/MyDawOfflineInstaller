#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod installer;
mod payload;
mod reaper;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

use installer::{run_installation, InstallRequest};
use payload::{discover_payload, missing_payload_summary, PayloadSummary};
use reaper::{
    detect_environment, inspect_portable_dir, launch_reaper, open_folder, PortableInspection,
    ReaperEnvironment,
};

const UI_HTML: &str = include_str!("../assets/ui.html");
const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

#[derive(Debug)]
enum UserEvent {
    IpcMessage(String),
    PushToUi(String),
    Quit,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum FrontendCommand {
    Init,
    InspectPortable { path: String },
    PickPortableFolder { current_path: Option<String> },
    PickReaperInstaller,
    PickPayloadZip,
    StartInstall { request: InstallRequest },
    StartReaper { path: String },
    OpenFolder { path: String },
    CloseApp,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BackendMessage {
    InitData {
        payload: PayloadSummary,
        env: ReaperEnvironment,
        portable_inspection: PortableInspection,
    },
    PortableInspected {
        inspection: PortableInspection,
    },
    ReaperInstallerPicked {
        path: String,
    },
    PayloadUpdated {
        payload: PayloadSummary,
        override_path: Option<String>,
    },
    InstallEvent {
        event: installer::InstallEvent,
    },
    ErrorToast {
        message: String,
    },
}

fn push_message(webview: &wry::WebView, msg: &BackendMessage) {
    if let Ok(json) = serde_json::to_string(msg) {
        let script = format!("window.__onBackendEvent && window.__onBackendEvent({json});");
        let _ = webview.evaluate_script(&script);
    }
}

fn center_window(window: &tao::window::Window) {
    if let Some(monitor) = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
    {
        let mon_pos = monitor.position();
        let mon_size = monitor.size();
        let win_size = window.outer_size();
        let x = mon_pos.x + ((mon_size.width as i32 - win_size.width as i32) / 2);
        let y = mon_pos.y + ((mon_size.height as i32 - win_size.height as i32) / 2);
        window.set_outer_position(PhysicalPosition::new(x.max(0), y.max(0)));
    }
}

fn current_exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mydaw-offline-installer"))
}

fn resolve_payload_summary(exe_path: &Path, override_zip: Option<&Path>) -> PayloadSummary {
    match discover_payload(exe_path, override_zip) {
        Ok(resolved) => resolved.to_summary(),
        Err(err) => missing_payload_summary(err),
    }
}

fn main() {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window_icon = Icon::from_rgba(WINDOW_ICON_RGBA.to_vec(), 64, 64).ok();

    let window = WindowBuilder::new()
        .with_title("MyDaw Offline Installer")
        .with_window_icon(window_icon)
        .with_inner_size(LogicalSize::new(800.0, 600.0))
        .with_min_inner_size(LogicalSize::new(720.0, 540.0))
        .with_resizable(true)
        .build(&event_loop)
        .expect("Failed to create application window");

    center_window(&window);

    let mut web_context =
        WebContext::new(Some(std::env::temp_dir().join("MyDawOfflineInstaller_WebView")));

    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_html(UI_HTML)
        .with_background_color((0x2A, 0x30, 0x3C, 0xFF))
        .with_ipc_handler(move |req| {
            let body = req.body().to_string();
            let _ = ipc_proxy.send_event(UserEvent::IpcMessage(body));
        })
        .build(&window)
        .expect("Failed to create native webview");

    let exe_path = current_exe_path();
    let mut override_payload_zip: Option<PathBuf> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Quit) => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::PushToUi(json)) => {
                let script =
                    format!("window.__onBackendEvent && window.__onBackendEvent({json});");
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(UserEvent::IpcMessage(raw)) => {
                let parsed: Result<FrontendCommand, _> = serde_json::from_str(&raw);
                let cmd = match parsed {
                    Ok(c) => c,
                    Err(e) => {
                        push_message(
                            &webview,
                            &BackendMessage::ErrorToast {
                                message: format!("Invalid UI command: {e}"),
                            },
                        );
                        return;
                    }
                };

                match cmd {
                    FrontendCommand::Init => {
                        let env = detect_environment(&exe_path);
                        let payload =
                            resolve_payload_summary(&exe_path, override_payload_zip.as_deref());
                        let portable_inspection =
                            inspect_portable_dir(Path::new(&env.default_portable_dir));
                        push_message(
                            &webview,
                            &BackendMessage::InitData {
                                payload,
                                env,
                                portable_inspection,
                            },
                        );
                    }
                    FrontendCommand::InspectPortable { path } => {
                        let inspection = inspect_portable_dir(Path::new(path.trim()));
                        push_message(&webview, &BackendMessage::PortableInspected { inspection });
                    }
                    FrontendCommand::PickPortableFolder { current_path } => {
                        let mut dialog = rfd::FileDialog::new()
                            .set_parent(&window)
                            .set_title("Select Portable REAPER Folder");
                        if let Some(ref cur) = current_path {
                            let p = Path::new(cur);
                            if p.is_dir() {
                                dialog = dialog.set_directory(p);
                            } else if let Some(parent) = p.parent() {
                                if parent.is_dir() {
                                    dialog = dialog.set_directory(parent);
                                }
                            }
                        }
                        if let Some(folder) = dialog.pick_folder() {
                            let inspection = inspect_portable_dir(&folder);
                            push_message(
                                &webview,
                                &BackendMessage::PortableInspected { inspection },
                            );
                        }
                    }
                    FrontendCommand::PickReaperInstaller => {
                        #[cfg(target_os = "macos")]
                        let dialog = rfd::FileDialog::new()
                            .set_parent(&window)
                            .set_title("Select official REAPER macOS installer (.dmg or REAPER.app)")
                            .add_filter("REAPER Installer (*.dmg, *.app)", &["dmg", "app"]);
                        #[cfg(not(target_os = "macos"))]
                        let dialog = rfd::FileDialog::new()
                            .set_parent(&window)
                            .set_title("Select official REAPER Windows installer")
                            .add_filter("REAPER Installer (*.exe)", &["exe"]);
                        if let Some(file) = dialog.pick_file() {
                            push_message(
                                &webview,
                                &BackendMessage::ReaperInstallerPicked {
                                    path: file.display().to_string(),
                                },
                            );
                        }
                    }
                    FrontendCommand::PickPayloadZip => {
                        let dialog = rfd::FileDialog::new()
                            .set_parent(&window)
                            .set_title("Select MyDaw Offline Payload ZIP")
                            .add_filter("ZIP Archive (*.zip)", &["zip"]);
                        if let Some(file) = dialog.pick_file() {
                            let summary = resolve_payload_summary(&exe_path, Some(&file));
                            let chosen = if summary.found {
                                override_payload_zip = Some(file.clone());
                                Some(file.display().to_string())
                            } else {
                                None
                            };
                            push_message(
                                &webview,
                                &BackendMessage::PayloadUpdated {
                                    payload: summary,
                                    override_path: chosen,
                                },
                            );
                        }
                    }
                    FrontendCommand::StartInstall { mut request } => {
                        if request.override_payload_zip.is_none() {
                            request.override_payload_zip = override_payload_zip
                                .as_ref()
                                .map(|p| p.display().to_string());
                        }
                        let worker_proxy = proxy.clone();
                        let worker_exe = exe_path.clone();
                        std::thread::spawn(move || {
                            let _ = run_installation(&request, &worker_exe, true, |ev| {
                                let wrapped = BackendMessage::InstallEvent { event: ev };
                                if let Ok(json) = serde_json::to_string(&wrapped) {
                                    let _ = worker_proxy.send_event(UserEvent::PushToUi(json));
                                }
                            });
                        });
                    }
                    FrontendCommand::StartReaper { path } => match launch_reaper(Path::new(&path)) {
                        Ok(()) => {
                            let _ = proxy.send_event(UserEvent::Quit);
                        }
                        Err(e) => {
                            push_message(&webview, &BackendMessage::ErrorToast { message: e });
                        }
                    },
                    FrontendCommand::OpenFolder { path } => {
                        if let Err(e) = open_folder(Path::new(&path)) {
                            push_message(&webview, &BackendMessage::ErrorToast { message: e });
                        }
                    }
                    FrontendCommand::CloseApp => {
                        let _ = proxy.send_event(UserEvent::Quit);
                    }
                }
            }
            _ => {}
        }
    });
}
