#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;
use tauri_plugin_shell::process::CommandEvent;
use tauri_plugin_shell::ShellExt;
use tokio::sync::Mutex;
use tokio::time::sleep;

struct AppState {
    sidecar_pid: Arc<Mutex<Option<u32>>>,
    port: u16,
}

async fn start_backend(
    app_handle: &tauri::AppHandle,
    state: &AppState,
) -> Result<(), Box<dyn std::error::Error>> {
    let port = state.port;
    let shell = app_handle.shell();

    let (mut rx, child) = if cfg!(debug_assertions) {
        // Development: run Python directly from repo root
        let python = if cfg!(target_os = "windows") {
            "venv\\Scripts\\python.exe"
        } else {
            "venv/bin/python3"
        };

        shell
            .command(python)
            .args([
                "-m",
                "uvicorn",
                "app:app",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .current_dir(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
            )
            .spawn()
            .map_err(|e| format!("Failed to spawn Python backend: {}", e))?
    } else {
        // Production: use the bundled sidecar
        shell
            .sidecar("odysseus-sidecar")
            .expect("Sidecar binary not found")
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .spawn()
            .map_err(|e| format!("Failed to spawn sidecar: {}", e))?
    };

    let pid = child.pid();
    {
        let mut guard = state.sidecar_pid.lock().await;
        *guard = Some(pid);
    }

    // Background task to log sidecar output
    let _app_handle_clone = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CommandEvent::Stdout(line) => {
                    if let Ok(text) = String::from_utf8(line) {
                        println!("[Backend] {}", text.trim());
                    }
                }
                CommandEvent::Stderr(line) => {
                    if let Ok(text) = String::from_utf8(line) {
                        eprintln!("[Backend err] {}", text.trim());
                    }
                }
                CommandEvent::Error(e) => {
                    eprintln!("[Backend error] {}", e);
                }
                CommandEvent::Terminated(payload) => {
                    println!(
                        "[Backend terminated] code={:?} signal={:?}",
                        payload.code, payload.signal
                    );
                }
                _ => {}
            }
        }
    });

    Ok(())
}

async fn wait_for_backend(port: u16) -> bool {
    let url = format!("http://127.0.0.1:{}/", port);
    for _ in 0..120 {
        if reqwest::get(&url).await.is_ok() {
            return true;
        }
        sleep(Duration::from_secs(1)).await;
    }
    false
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_os::init())
        .manage(AppState {
            sidecar_pid: Arc::new(Mutex::new(None)),
            port: 7860,
        })
        .setup(|app| {
            let app_handle = app.handle().clone();
            let window = app.get_webview_window("main").expect("Main window not found");
            let state: tauri::State<AppState> = app.state();
            let port = state.port;

            tauri::async_runtime::spawn(async move {
                println!("Starting Odysseus backend on port {}...", port);
                if let Err(e) = start_backend(&app_handle, &app_handle.state::<AppState>()).await {
                    eprintln!("Failed to start backend: {}", e);
                    return;
                }

                println!("Waiting for backend to be ready...");
                if !wait_for_backend(port).await {
                    eprintln!("Backend did not become ready in time.");
                    return;
                }

                println!("Backend is ready. Loading UI...");
                let _ = window.eval(&format!(
                    "window.location.replace('http://127.0.0.1:{}/')",
                    port
                ));
                let _ = window.show();
                let _ = window.set_focus();
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let state: tauri::State<AppState> = window.state();
                tauri::async_runtime::block_on(async {
                    let guard = state.sidecar_pid.lock().await;
                    if let Some(pid) = *guard {
                        let shell = window.app_handle().shell();
                        let _ = shell
                            .command("kill")
                            .args(["-9", &pid.to_string()])
                            .spawn();
                    }
                });
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn main() {
    run();
}
