use std::num::NonZeroU16;

use mdns_sd::{Receiver, ResolvedService, ServiceEvent};

use super::*;
use crate::backend::{DeviceKey, DiscoveryEvent};
use crate::printer::{
    ColorMode, PrinterCapabilities, PrinterDescription, PrinterState, PrinterStatus, Sides,
};

#[tokio::test]
#[ignore = "Requires an IPv4 multicast interface"]
async fn updates_txt_and_withdraws_removed_queue() {
    let namespace = Uuid::new_v4();
    let registry = PrinterRegistry::new(namespace);
    let browser = ServiceDaemon::new().unwrap();
    let events = browser.browse(IPP_SUBTYPE).unwrap();
    let shutdown = CancellationToken::new();
    let publishing = tokio::spawn({
        let registry = registry.clone();
        let shutdown = shutdown.clone();
        async move { publish("0.0.0.0:8631".parse().unwrap(), &registry, shutdown).await }
    });
    let name = format!("rustipp test {}", &namespace.simple().to_string()[..8]);
    let register = |model: &str| {
        registry.apply(
            "test",
            DiscoveryEvent::Upsert {
                key: DeviceKey::Primary,
                description: PrinterDescription {
                    name: name.clone(),
                    make_and_model: model.into(),
                    capabilities: PrinterCapabilities {
                        media: Vec::new(),
                        resolutions: Vec::new(),
                        color_modes: vec![ColorMode::Monochrome],
                        sides: vec![Sides::OneSided],
                        document_formats: Vec::new(),
                        copies: NonZeroU16::MIN..=NonZeroU16::MIN,
                    },
                },
                status: PrinterStatus {
                    state: PrinterState::Idle,
                    accepting_jobs: false,
                    ready_media: Vec::new(),
                },
            },
        );
    };

    register("Initial model");
    let initial = resolved(&events, &name, "Initial model").await;
    assert_eq!(initial.get_port(), 8631);
    assert_eq!(initial.get_property_val_str("rp"), Some("ipp/test"));

    register("Updated model");
    let updated = resolved(&events, &name, "Updated model").await;
    assert_eq!(initial.get_fullname(), updated.get_fullname());
    assert_eq!(
        initial.get_property_val_str("UUID"),
        updated.get_property_val_str("UUID")
    );

    registry.apply(
        "test",
        DiscoveryEvent::Removed {
            key: DeviceKey::Primary,
        },
    );
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let ServiceEvent::ServiceRemoved(_, fullname) = events.recv_async().await.unwrap()
                && fullname == updated.fullname
            {
                break;
            }
        }
    })
    .await
    .expect("Removed printer should send a DNS-SD goodbye");

    shutdown.cancel();
    publishing.await.unwrap().unwrap();
    browser.shutdown().unwrap().recv_async().await.unwrap();
}

async fn resolved(
    events: &Receiver<ServiceEvent>,
    name: &str,
    model: &str,
) -> Box<ResolvedService> {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let ServiceEvent::ServiceResolved(service) = events.recv_async().await.unwrap()
                && service.fullname.starts_with(name)
                && service.get_property_val_str("ty") == Some(model)
            {
                break service;
            }
        }
    })
    .await
    .expect("Expected DNS-SD announcement")
}
