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
