use std::process::Command;

#[test]
fn discovers_virtual_printer_and_preserves_its_id_across_starts() {
    let state = tempfile::tempdir().unwrap();
    let list = |dpi| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustipp"))
            .arg("--state-dir")
            .arg(state.path())
            .args(["--list-printers", "--virtual-dpi", dpi])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let first = list("300");
    let second = list("600");

    let id = first
        .strip_prefix("Virtual Printer\t/ipp/virtual\t300 dpi\t")
        .unwrap()
        .trim();
    assert!(uuid::Uuid::parse_str(id).is_ok());
    assert_eq!(
        second,
        format!("Virtual Printer\t/ipp/virtual\t600 dpi\t{id}\n")
    );
}
