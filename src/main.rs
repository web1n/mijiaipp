#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod tray;

use std::io;
use std::num::{NonZeroU8, NonZeroU16};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rustipp::backend::{Backend, BackendManager, MijiaBackend, VirtualBackend};
use rustipp::job::Jobs;
use rustipp::printer::{PrinterRegistry, load_or_create_namespace};
use rustipp::transport::bluetooth::BluetoothHub;
use rustipp::{dnssd, ipp};
use tauri::Manager;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const IPP_ADDRESS: &str = "0.0.0.0:8631";

struct Desktop {
    jobs: Jobs,
    registry: PrinterRegistry,
    manager: Arc<BackendManager>,
    ready: AtomicBool,
    error: Mutex<Option<String>>,
    shutdown: CancellationToken,
}

fn main() -> io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(io::stderr)
        .init();
    let enable_virtual_printer = std::env::args_os().skip(1).any(|arg| arg == "--virtual");
    let app = tauri::Builder::default()
        .on_window_event(tray::handle_window_event)
        .setup(move |app| {
            tray::setup(app)?;
            #[cfg(target_os = "macos")]
            rustipp::transport::bluetooth::install_desktop_loop()?;
            let data = dirs::data_local_dir()
                .ok_or_else(|| io::Error::other("Local data directory unavailable"))?;
            let state_dir = data.join("rustipp");
            let mut manager = BackendManager::new();
            if enable_virtual_printer {
                manager.register(Arc::new(VirtualBackend::new(
                    NonZeroU16::new(300).unwrap(),
                    NonZeroU8::MIN,
                )))?;
            }
            manager.register(Arc::new(MijiaBackend::new(Arc::new(BluetoothHub::new()))))?;
            let desktop = Arc::new(Desktop {
                registry: PrinterRegistry::new(load_or_create_namespace(&state_dir)?),
                jobs: Jobs::new(&state_dir),
                manager: Arc::new(manager),
                ready: AtomicBool::new(false),
                error: Mutex::new(None),
                shutdown: CancellationToken::new(),
            });
            app.manage(desktop.clone());
            #[cfg(target_os = "macos")]
            pump_bluetooth(app.handle().clone(), desktop.clone());

            tauri::async_runtime::spawn(run_ipp(desktop.clone()));
            tauri::async_runtime::spawn(async move {
                let discovery = desktop
                    .manager
                    .discover_all(&desktop.registry, desktop.shutdown.clone());
                tokio::pin!(discovery);
                let result = tokio::select! {
                    result = &mut discovery => result,
                    () = desktop.manager.wait_ready() => {
                        desktop.ready.store(true, Ordering::Relaxed);
                        discovery.await
                    }
                };
                if let Err(error) = result {
                    *desktop.error.lock().unwrap() = Some(error.to_string());
                }
                desktop.ready.store(true, Ordering::Relaxed);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::discovery_snapshot,
            commands::refresh_devices,
        ])
        .build(tauri::generate_context!())
        .map_err(io::Error::other)?;
    app.run(|handle, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => tray::show_window(handle),
        tauri::RunEvent::Exit => {
            handle.state::<Arc<Desktop>>().shutdown.cancel();
        }
        _ => {}
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn pump_bluetooth(app: tauri::AppHandle, desktop: Arc<Desktop>) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(25));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = desktop.shutdown.cancelled() => break,
                _ = interval.tick() => {}
            }
            let (send, receive) = tokio::sync::oneshot::channel();
            if app
                .run_on_main_thread(move || {
                    rustipp::transport::bluetooth::tick_desktop_loop();
                    let _ = send.send(());
                })
                .is_err()
            {
                break;
            }
            if receive.await.is_err() {
                break;
            }
        }
    });
}

async fn run_ipp(desktop: Arc<Desktop>) {
    if let Err(error) = serve_ipp(&desktop).await {
        *desktop.error.lock().unwrap() = Some(format!("IPP {IPP_ADDRESS} · {error}"));
    }
}

async fn serve_ipp(desktop: &Desktop) -> io::Result<()> {
    let listener = TcpListener::bind(IPP_ADDRESS).await?;
    let address = listener.local_addr()?;
    let shutdown = desktop.shutdown.child_token();
    let backend: Arc<dyn Backend> = desktop.manager.clone();
    let http = async {
        let result = ipp::serve(
            listener,
            &desktop.registry,
            &desktop.jobs,
            backend.clone(),
            shutdown.clone(),
        )
        .await;
        shutdown.cancel();
        result
    };
    let publish = async {
        if let Err(error) = dnssd::publish(address, &desktop.registry, shutdown.clone()).await {
            tracing::warn!(%error, "IPP DNS-SD registration failed");
        }
    };
    let (result, _, _) = tokio::join!(
        http,
        publish,
        desktop
            .jobs
            .run(&desktop.registry, backend.clone(), shutdown.clone())
    );
    result
}
