use super::*;

#[tokio::test]
async fn unsupported_major_version_returns_closest_version_and_original_id() {
    let header = Header {
        version: [3, 0],
        code: GET_PRINTER_ATTRIBUTES,
        id: 47,
    };
    let authority = "localhost:8631".parse().unwrap();
    let state = tempfile::tempdir().unwrap();
    let jobs = Jobs::new(state.path());
    let backend =
        crate::backend::VirtualBackend::new(std::num::NonZeroU16::MIN, std::num::NonZeroU8::MIN);
    let context = RequestContext {
        printer: None,
        authority: &authority,
        local_port: 8631,
        path: "/ipp/virtual",
        queue_path: "/ipp/virtual",
        peer: "127.0.0.1".parse().unwrap(),
        jobs: &jobs,
        backend: &backend,
        started: Instant::now(),
        started_utc: OffsetDateTime::now_utc(),
    };
    let response = respond(
        &wire::encode(header, &[]),
        &mut tokio::io::empty(),
        &context,
    )
    .await
    .unwrap();
    let actual = Header::read(&mut response.as_slice()).unwrap();
    assert_eq!(
        actual,
        Header {
            version: [2, 0],
            code: VERSION_UNSUPPORTED,
            id: 47,
        }
    );
}

#[test]
fn invalid_host_port_does_not_default_to_631() {
    assert!(!valid_authority(&"printer:65536".parse().unwrap()));
    assert!(valid_authority(&"[::1]:8631".parse().unwrap()));
}

#[test]
fn accepts_resolved_ip_host_with_mdns_printer_uri() {
    let http_host: Authority = "192.168.1.20:8631".parse().unwrap();
    let host_without_port: Authority = "rustipp-1234.local".parse().unwrap();
    let mdns_target: Authority = "rustipp-1234.local.:8631".parse().unwrap();
    let wrong_port: Authority = "rustipp-1234.local.:9999".parse().unwrap();
    assert!(compatible_authority(&mdns_target, &http_host, 8631));
    assert!(compatible_authority(&mdns_target, &host_without_port, 8631));
    assert!(!compatible_authority(&wrong_port, &http_host, 8631));
}

#[test]
fn ipp_features_require_pwg_raster_and_jpeg_for_color() {
    let dpi = std::num::NonZeroU16::new(300).unwrap();
    let mut capabilities = crate::printer::PrinterCapabilities {
        media: Vec::new(),
        input_trays: Vec::new(),
        resolutions: Vec::new(),
        color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
        qualities: Vec::new(),
        output_bins: Vec::new(),
        sides: Vec::new(),
        document_formats: vec![crate::document::PWG_RASTER.into()],
        copies: dpi..=dpi,
        pages_per_minute: None,
        color_pages_per_minute: None,
    };
    assert!(attributes::ipp_features(&capabilities).is_empty());

    capabilities
        .document_formats
        .push(crate::document::JPEG.into());
    assert_eq!(
        attributes::ipp_features(&capabilities),
        ["ipp-everywhere", "ipp-everywhere-server"]
    );

    capabilities.color_modes = vec![ColorMode::Monochrome];
    capabilities.document_formats = vec![crate::document::PWG_RASTER.into()];
    assert_eq!(
        attributes::ipp_features(&capabilities),
        ["ipp-everywhere", "ipp-everywhere-server"]
    );
}
