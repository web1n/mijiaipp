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
        .strip_prefix("RustIPP Virtual Printer\t/ipp/virtual\t300 dpi\t")
        .unwrap()
        .trim();
    assert!(uuid::Uuid::parse_str(id).is_ok());
    assert_eq!(
        second,
        format!("RustIPP Virtual Printer\t/ipp/virtual\t600 dpi\t{id}\n")
    );
}

#[test]
fn discovers_multiple_virtual_printers_with_distinct_paths() {
    let state = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rustipp"))
        .args(["--list-printers", "--virtual-printers", "2", "--state-dir"])
        .arg(state.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let listed = String::from_utf8(output.stdout).unwrap();
    let printers: std::collections::BTreeMap<_, _> = listed
        .lines()
        .map(|line| {
            let columns: Vec<_> = line.split('\t').collect();
            (columns[0], (columns[1], columns[3]))
        })
        .collect();
    assert_eq!(printers.len(), 2);
    let (primary_path, primary_id) = printers["RustIPP Virtual Printer"];
    let (second_path, second_id) = printers["RustIPP Virtual Printer 2"];
    assert_eq!(primary_path, "/ipp/virtual");
    assert_eq!(second_path, format!("/ipp/virtual/{second_id}"));
    assert_ne!(primary_id, second_id);
}
