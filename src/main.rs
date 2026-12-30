use std::io::{self, Write};
use std::net::SocketAddr;
use std::num::{NonZeroU8, NonZeroU16};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
#[cfg(feature = "mijia")]
use rustipp::backend::MijiaBackend;
use rustipp::backend::{Backend, BackendManager, VirtualBackend};
use rustipp::job::Jobs;
use rustipp::printer::{PrinterRegistry, PrinterSite, load_or_create_namespace};
#[cfg(feature = "mijia")]
use rustipp::transport::bluetooth::BluetoothHub;
use rustipp::{dnssd, ipp};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "Manage local printers for IPP")]
struct Args {
    /// Print the discovered virtual printer and exit
    #[arg(long)]
    list_printers: bool,

    /// Print all observed devices and exit
    #[arg(long)]
    list_devices: bool,

    /// Disable the builtin virtual printer backend
    #[arg(long)]
    no_virtual: bool,

    /// Enable the Mijia Pocket Photo Printer Pro Bluetooth backend
    #[cfg(feature = "mijia")]
    #[arg(long)]
    mijia: bool,

    /// Resolution of the virtual printer in dots per inch
    #[arg(long, default_value = "300", value_parser = clap::value_parser!(u16).range(1..=600))]
    virtual_dpi: u16,

    /// Number of independent virtual printers
    #[arg(long, default_value = "1")]
    virtual_printers: NonZeroU8,

    /// Nominal monochrome pages per minute for virtual printers
    #[arg(long, default_value_t = VirtualBackend::DEFAULT_PAGES_PER_MINUTE)]
    virtual_pages_per_minute: u16,

    /// Nominal color pages per minute for virtual printers
    #[arg(long, default_value_t = VirtualBackend::DEFAULT_PAGES_PER_MINUTE)]
    virtual_color_pages_per_minute: u16,

    /// IPP listen address
    #[arg(long, default_value = "127.0.0.1:8631")]
    listen: SocketAddr,

    /// Disable DNS-SD publishing on a LAN listener
    #[arg(long)]
    no_dnssd: bool,

    /// Directory for persistent printer identity
    #[arg(long)]
    state_dir: Option<PathBuf>,

    /// Location shown to IPP and Bonjour clients
    #[arg(long, default_value = "", value_parser = printer_text::<127>)]
    printer_location: String,

    /// Organization shown to IPP clients
    #[arg(long, default_value = "", value_parser = printer_text::<1023>)]
    printer_organization: String,

    /// Department or organizational unit shown to IPP clients
    #[arg(long, default_value = "", value_parser = printer_text::<1023>)]
    printer_organizational_unit: String,
}

fn printer_text<const LIMIT: usize>(value: &str) -> Result<String, String> {
    if value.len() > LIMIT {
        return Err(format!("Printer text must be at most {LIMIT} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err("Printer text must not contain control characters".into());
    }
    Ok(value.into())
}

fn main() -> io::Result<()> {
    #[cfg(all(target_os = "macos", feature = "bluetooth"))]
    {
        rustipp::transport::bluetooth::run_macos_main_loop(run_runtime)
    }
    #[cfg(not(all(target_os = "macos", feature = "bluetooth")))]
    {
        run_runtime()
    }
}

fn run_runtime() -> io::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async_main())
}

async fn async_main() -> io::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(io::stderr)
        .init();

    let state_dir = args
        .state_dir
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("rustipp")))
        .ok_or_else(|| {
            io::Error::other("Use --state-dir when the local data directory is unavailable")
        })?;
    let registry = PrinterRegistry::new(load_or_create_namespace(&state_dir)?);
    let dpi = NonZeroU16::new(args.virtual_dpi).expect("CLI validates a positive resolution");
    let site = PrinterSite {
        location: args.printer_location,
        organization: args.printer_organization,
        organizational_unit: args.printer_organizational_unit,
    };
    let mut manager = BackendManager::new();
    if !args.no_virtual {
        manager.register(Arc::new(
            VirtualBackend::new(dpi, args.virtual_printers)
                .with_print_speed(
                    args.virtual_pages_per_minute,
                    args.virtual_color_pages_per_minute,
                )
                .with_site(site.clone()),
        ))?;
    }
    #[cfg(feature = "mijia")]
    if args.mijia {
        let bluetooth = Arc::new(BluetoothHub::new());
        manager.register(Arc::new(MijiaBackend::new(bluetooth).with_site(site)))?;
    }
    let manager = Arc::new(manager);
    let shutdown = CancellationToken::new();
    let mut snapshots = registry.subscribe();
    let discovery = manager.discover_all(&registry, shutdown.clone());
    tokio::pin!(discovery);

    let result = if args.list_printers || args.list_devices {
        tokio::select! {
            result = &mut discovery => return discovery_ended(result),
            () = manager.wait_ready() => {
                let snapshot = snapshots.borrow_and_update().clone();
                let mut output = io::stdout().lock();
                if args.list_devices {
                    for device in snapshot.devices.values() {
                        let address = device.address.as_deref().unwrap_or("-");
                        let printer_id = device
                            .printer_id
                            .map_or_else(|| "-".into(), |id| id.to_string());
                        let mut extras = Vec::new();
                        if let Some(telemetry) = &device.telemetry {
                            if let Some(fw) = &telemetry.firmware_version {
                                extras.push(format!("fw={fw}"));
                            }
                            if let Some(battery) = telemetry.battery_level {
                                extras.push(format!("battery={battery}%"));
                            }
                        }
                        if extras.is_empty() {
                            writeln!(
                                output,
                                "{}\t{}\t{}\tonline={}\t{}",
                                device.name,
                                device.backend,
                                address,
                                device.online,
                                printer_id
                            )?;
                        } else {
                            writeln!(
                                output,
                                "{}\t{}\t{}\tonline={}\t{}\t{}",
                                device.name,
                                device.backend,
                                address,
                                device.online,
                                printer_id,
                                extras.join("\t")
                            )?;
                        }
                    }
                } else {
                    for printer in snapshot.printers.values() {
                        let dpi = printer.description.capabilities.resolutions[0].x_dpi;
                        writeln!(
                            output,
                            "{}\t{}\t{} dpi\t{}",
                            printer.description.name,
                            printer.resource_path,
                            dpi,
                            printer.id
                        )?;
                    }
                }
                Ok(())
            }
        }
    } else {
        tokio::select! {
            result = &mut discovery => return discovery_ended(result),
            () = manager.wait_ready() => {}
        }
        let stopping = shutdown_signal()?;
        let listener = TcpListener::bind(args.listen).await?;
        let jobs = Jobs::new(&state_dir);
        let backend: Arc<dyn Backend> = manager.clone();
        let server = async {
            let network = async {
                let result = serve(
                    listener,
                    &registry,
                    &jobs,
                    backend.clone(),
                    shutdown.clone(),
                    !args.no_dnssd,
                )
                .await;
                shutdown.cancel();
                result
            };
            tokio::join!(
                network,
                jobs.run(&registry, backend.clone(), shutdown.clone())
            )
            .0
        };
        tokio::pin!(server);
        tokio::select! {
            result = &mut discovery => return discovery_ended(result),
            result = &mut server => result,
            result = stopping => {
                shutdown.cancel();
                server.await.and(result)
            }
        }
    };

    shutdown.cancel();
    discovery.await?;
    result
}

fn shutdown_signal() -> io::Result<impl Future<Output = io::Result<()>>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    Ok(async move {
        #[cfg(unix)]
        return tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        };

        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    })
}

async fn serve(
    listener: TcpListener,
    registry: &PrinterRegistry,
    jobs: &Jobs,
    backend: Arc<dyn Backend>,
    shutdown: CancellationToken,
    publish: bool,
) -> io::Result<()> {
    let address = listener.local_addr()?;
    if !publish || address.ip().is_loopback() {
        return ipp::serve(listener, registry, jobs, backend, shutdown).await;
    }

    let http = async {
        let result = ipp::serve(listener, registry, jobs, backend, shutdown.clone()).await;
        shutdown.cancel();
        result
    };
    let discovery = async {
        let result = dnssd::publish(address, registry, shutdown.clone()).await;
        shutdown.cancel();
        result
    };
    let (http, discovery) = tokio::join!(http, discovery);
    discovery.and(http)
}

fn discovery_ended(result: io::Result<()>) -> io::Result<()> {
    result.and(Err(io::Error::other(
        "Virtual printer discovery ended unexpectedly",
    )))
}
