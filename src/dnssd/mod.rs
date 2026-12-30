mod advertisement;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use mdns_sd::{DaemonEvent, Error, IfKind, ServiceDaemon, ServiceInfo};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::printer::{Printer, PrinterRegistry, PrinterState, RegistrySnapshot, StopReason};

use advertisement::Advertisement;

const IPP_SUBTYPE: &str = "_print._sub._ipp._tcp.local.";
const AIRPRINT_SUBTYPE: &str = "_universal._sub._ipp._tcp.local.";
const LEGACY_TYPE: &str = "_printer._tcp.local.";
const DAEMON_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn publish(
    listener: SocketAddr,
    registry: &PrinterRegistry,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let daemon = ServiceDaemon::new().map_err(io::Error::other)?;
    let airprint = match ServiceDaemon::new() {
        Ok(daemon) => daemon,
        Err(error) => {
            stop(&daemon).await?;
            return Err(io::Error::other(error));
        }
    };
    let mut publisher = Publisher {
        daemon,
        airprint,
        listener,
        registered: BTreeMap::new(),
        minimum_suffixes: HashMap::new(),
    };
    let result = publisher.run(registry, shutdown).await;
    let (primary, airprint) = tokio::join!(stop(&publisher.daemon), stop(&publisher.airprint));
    result.and(primary).and(airprint)
}

struct Publisher {
    daemon: ServiceDaemon,
    // mdns-sd stores one subtype per service, so the AirPrint PTR has its own registration
    airprint: ServiceDaemon,
    listener: SocketAddr,
    registered: BTreeMap<Uuid, Registration>,
    minimum_suffixes: HashMap<Uuid, u32>,
}

struct Registration {
    advertisement: Advertisement,
    services: [ServiceInfo; 2],
    airprint: Option<ServiceInfo>,
}

impl Publisher {
    async fn run(
        &mut self,
        registry: &PrinterRegistry,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        for daemon in [&self.daemon, &self.airprint] {
            daemon
                .disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])
                .map_err(io::Error::other)?;
        }
        let events = self.daemon.monitor().map_err(io::Error::other)?;
        let airprint_events = self.airprint.monitor().map_err(io::Error::other)?;
        let mut snapshots = registry.subscribe();

        loop {
            let snapshot = snapshots.borrow_and_update().clone();
            self.reconcile(&snapshot).await?;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return Ok(()),
                    result = snapshots.changed() => {
                        result.map_err(io::Error::other)?;
                        break;
                    }
                    event = events.recv_async() => {
                        if self.daemon_event(event.map_err(io::Error::other)?) {
                            break;
                        }
                    }
                    event = airprint_events.recv_async() => {
                        if self.daemon_event(event.map_err(io::Error::other)?) {
                            break;
                        }
                    }
                }
            }
        }
    }

    async fn reconcile(&mut self, snapshot: &RegistrySnapshot) -> io::Result<()> {
        self.minimum_suffixes
            .retain(|id, _| snapshot.printers.get(id).is_some_and(is_advertisable));
        let mut plan = BTreeMap::new();
        let mut occupied = HashSet::new();
        let mut printers: Vec<_> = snapshot
            .printers
            .values()
            .filter(|printer| is_advertisable(printer))
            .collect();
        printers.sort_by_key(|printer| !self.registered.contains_key(&printer.id));
        for printer in printers {
            let mut suffix = self.minimum_suffixes.get(&printer.id).copied().unwrap_or(1);
            loop {
                let name = advertisement::instance_name(&printer.description.name, suffix);
                if occupied.insert(name.to_lowercase()) {
                    plan.insert(
                        printer.id,
                        Advertisement::new(printer, name, suffix, self.listener.port()),
                    );
                    break;
                }
                suffix += 1;
            }
        }

        let retired: Vec<_> = self
            .registered
            .iter()
            .filter(|(id, existing)| {
                plan.get(id)
                    .is_none_or(|target| target.instance != existing.advertisement.instance)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in retired {
            let registration = self
                .registered
                .remove(&id)
                .expect("Registration is present");
            for info in &registration.services {
                unregister(&self.daemon, info).await?;
            }
            if let Some(info) = &registration.airprint {
                unregister(&self.airprint, info).await?;
            }
            info!(
                printer_id = %id,
                name = %registration.advertisement.instance,
                "DNS-SD service withdrawn"
            );
        }

        for (id, advertisement) in plan {
            if self
                .registered
                .get(&id)
                .is_some_and(|current| current.advertisement == advertisement)
            {
                continue;
            }
            let services = [
                self.service(
                    &advertisement,
                    IPP_SUBTYPE,
                    self.listener.port(),
                    &advertisement.txt,
                )?,
                self.service(&advertisement, LEGACY_TYPE, 0, &[])?,
            ];
            let airprint = if advertisement.txt.iter().any(|(name, _)| *name == "URF") {
                Some(self.service(
                    &advertisement,
                    AIRPRINT_SUBTYPE,
                    self.listener.port(),
                    &advertisement.txt,
                )?)
            } else {
                if let Some(info) = self
                    .registered
                    .get(&id)
                    .and_then(|current| current.airprint.as_ref())
                {
                    unregister(&self.airprint, info).await?;
                }
                None
            };
            for service in &services {
                command(|| self.daemon.register(service.clone())).await?;
            }
            if let Some(info) = &airprint {
                command(|| self.airprint.register(info.clone())).await?;
            }
            self.registered.insert(
                id,
                Registration {
                    advertisement,
                    services,
                    airprint,
                },
            );
        }
        Ok(())
    }

    fn service(
        &self,
        advertisement: &Advertisement,
        kind: &str,
        port: u16,
        txt: &[(&str, String)],
    ) -> io::Result<ServiceInfo> {
        let address = self.listener.ip();
        let ip = if address.is_unspecified() {
            String::new()
        } else {
            address.to_string()
        };
        let mut service = ServiceInfo::new(
            kind,
            &advertisement.instance,
            &advertisement.hostname,
            ip,
            port,
            txt,
        )
        .map_err(io::Error::other)?;
        if address.is_unspecified() {
            service = service.enable_addr_auto();
        }
        let interface = match self.listener {
            SocketAddr::V6(address) if address.scope_id() != 0 => {
                IfKind::IndexV6(address.scope_id())
            }
            _ => match address {
                IpAddr::V4(address) if address.is_unspecified() => IfKind::IPv4,
                IpAddr::V6(address) if address.is_unspecified() => IfKind::IPv6,
                address => IfKind::Addr(address),
            },
        };
        service.set_interfaces(vec![interface]);
        Ok(service)
    }

    fn daemon_event(&mut self, event: DaemonEvent) -> bool {
        match event {
            DaemonEvent::NameChange(change) => {
                let registration = self.registered.iter().find(|(_, registration)| {
                    registration.services.iter().any(|service| {
                        service
                            .get_fullname()
                            .eq_ignore_ascii_case(&change.original)
                    })
                });
                if let Some((id, registration)) = registration {
                    self.minimum_suffixes
                        .insert(*id, registration.advertisement.suffix + 1);
                    info!(printer_id = %id, name = %change.original, interface = %change.intf_name, "DNS-SD instance name conflict");
                    return true;
                }
                debug!(name = %change.original, renamed = %change.new_name, "mDNS host name changed");
            }
            DaemonEvent::Announce(name, interface) => {
                info!(%name, %interface, "DNS-SD service announced")
            }
            DaemonEvent::IpAdd(address) => debug!(%address, "mDNS interface address added"),
            DaemonEvent::IpDel(address) => debug!(%address, "mDNS interface address removed"),
            DaemonEvent::Error(error) => warn!(%error, "mDNS daemon reported an error"),
            _ => {}
        }
        false
    }
}

fn is_advertisable(printer: &Printer) -> bool {
    printer.status.state != PrinterState::Stopped(StopReason::Offline)
}

async fn unregister(daemon: &ServiceDaemon, info: &ServiceInfo) -> io::Result<()> {
    let removed = command(|| daemon.unregister(info.get_fullname())).await?;
    tokio::time::timeout(DAEMON_TIMEOUT, removed.recv_async())
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
    Ok(())
}

async fn stop(daemon: &ServiceDaemon) -> io::Result<()> {
    let stopped = command(|| daemon.shutdown()).await?;
    tokio::time::timeout(DAEMON_TIMEOUT, stopped.recv_async())
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
    Ok(())
}

async fn command<T>(mut send: impl FnMut() -> Result<T, Error>) -> io::Result<T> {
    tokio::time::timeout(DAEMON_TIMEOUT, async {
        loop {
            match send() {
                Err(Error::Again) => tokio::time::sleep(Duration::from_millis(10)).await,
                result => return result.map_err(io::Error::other),
            }
        }
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests;
