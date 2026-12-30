use std::num::NonZeroU16;

use mdns_sd::{Receiver, ResolvedService, ServiceEvent};

use super::*;
use crate::backend::{DeviceKey, DiscoveryEvent};
use crate::printer::{
    ColorMode, PrinterCapabilities, PrinterDescription, PrinterState, PrinterStatus, Resolution,
    Sides, StopReason,
};

#[test]
fn skips_offline_printers_from_dnssd_advertisement() {
    let registry = PrinterRegistry::new(Uuid::new_v4());
    let description = PrinterDescription {
        name: "Pocket Printer".into(),
        make_and_model: "Test Printer".into(),
        site: Default::default(),
        capabilities: PrinterCapabilities {
            media: Vec::new(),
            input_trays: Vec::new(),
            resolutions: vec![Resolution {
                x_dpi: NonZeroU16::MIN,
                y_dpi: NonZeroU16::MIN,
            }],
            color_modes: vec![ColorMode::Monochrome],
            qualities: Vec::new(),
            output_bins: Vec::new(),
            sides: vec![Sides::OneSided],
            document_formats: vec![crate::document::URF.into()],
            copies: NonZeroU16::MIN..=NonZeroU16::MIN,
            pages_per_minute: None,
            color_pages_per_minute: None,
        },
    };
    registry.apply(
        "test",
        DiscoveryEvent::Upsert {
            key: DeviceKey::Primary,
            description: Box::new(description),
            status: PrinterStatus::offline(),
        },
    );
    let offline = registry
        .subscribe()
        .borrow()
        .printers
        .values()
        .next()
        .cloned()
        .unwrap();
    assert!(!is_advertisable(&offline));

    registry.apply(
        "test",
        DiscoveryEvent::Status {
            key: DeviceKey::Primary,
            status: PrinterStatus {
                state: PrinterState::Idle,
                accepting_jobs: true,
                ready_media: Vec::new(),
                telemetry: None,
            },
        },
    );
    let online = registry
        .subscribe()
        .borrow()
        .printers
        .values()
        .next()
        .cloned()
        .unwrap();
    assert!(is_advertisable(&online));

    registry.apply(
        "test",
        DiscoveryEvent::Status {
            key: DeviceKey::Primary,
            status: PrinterStatus {
                state: PrinterState::Stopped(StopReason::MediaEmpty),
                accepting_jobs: false,
                ready_media: Vec::new(),
                telemetry: None,
            },
        },
    );
    let media_empty = registry
        .subscribe()
        .borrow()
        .printers
        .values()
        .next()
        .cloned()
        .unwrap();
    assert!(is_advertisable(&media_empty));
}

#[tokio::test]
#[ignore = "Requires an IPv4 multicast interface"]
async fn updates_txt_and_withdraws_removed_queue() {
    let namespace = Uuid::new_v4();
    let registry = PrinterRegistry::new(namespace);
    let browser = ServiceDaemon::new().unwrap();
    let events = browser.browse(IPP_SUBTYPE).unwrap();
    let airprint = browser.browse(AIRPRINT_SUBTYPE).unwrap();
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
                description: Box::new(PrinterDescription {
                    name: name.clone(),
                    make_and_model: model.into(),
                    site: crate::printer::PrinterSite {
                        location: "Test Room".into(),
                        ..Default::default()
                    },
                    capabilities: PrinterCapabilities {
                        media: Vec::new(),
                        input_trays: Vec::new(),
                        resolutions: vec![Resolution {
                            x_dpi: NonZeroU16::MIN,
                            y_dpi: NonZeroU16::MIN,
                        }],
                        color_modes: vec![ColorMode::Monochrome],
                        qualities: Vec::new(),
                        output_bins: Vec::new(),
                        sides: vec![Sides::OneSided],
                        document_formats: vec![crate::document::URF.into()],
                        copies: NonZeroU16::MIN..=NonZeroU16::MIN,
                        pages_per_minute: None,
                        color_pages_per_minute: None,
                    },
                }),
                status: PrinterStatus {
                    state: PrinterState::Idle,
                    accepting_jobs: false,
                    ready_media: Vec::new(),
                    telemetry: None,
                },
            },
        );
    };

    register("Initial model");
    let initial = resolved(&events, &name, "Initial model").await;
    let initial_airprint = resolved(&airprint, &name, "Initial model").await;
    assert_eq!(initial.get_port(), 8631);
    assert_eq!(initial.get_property_val_str("rp"), Some("ipp/print/test"));
    assert_eq!(initial.get_property_val_str("note"), Some("Test Room"));
    assert_eq!(
        initial_airprint.get_property_val_str("note"),
        Some("Test Room")
    );
    let host = initial.get_hostname().trim_end_matches('.');
    let admin_url = format!("http://{host}:8631/about");
    assert_eq!(
        initial.get_property_val_str("adminurl"),
        Some(admin_url.as_str())
    );
    assert_eq!(
        initial_airprint.get_property_val_str("adminurl"),
        Some(admin_url.as_str())
    );
    assert_eq!(initial.get_fullname(), initial_airprint.get_fullname());

    register("Updated model");
    let updated = resolved(&events, &name, "Updated model").await;
    let updated_airprint = resolved(&airprint, &name, "Updated model").await;
    assert_eq!(updated.get_hostname(), updated_airprint.get_hostname());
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
    tokio::join!(
        removed(&events, &updated.fullname),
        removed(&airprint, &updated.fullname)
    );

    shutdown.cancel();
    publishing.await.unwrap().unwrap();
    browser.shutdown().unwrap().recv_async().await.unwrap();
}

async fn removed(events: &Receiver<ServiceEvent>, expected: &str) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let ServiceEvent::ServiceRemoved(_, fullname) = events.recv_async().await.unwrap()
                && fullname == expected
            {
                break;
            }
        }
    })
    .await
    .expect("Removed printer should send a DNS-SD goodbye");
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
