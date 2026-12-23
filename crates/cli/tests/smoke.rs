use std::process::Command;

#[test]
fn prints_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_acidburn"))
        .arg("--version")
        .output()
        .expect("acidburn should start");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("version should be UTF-8");
    assert_eq!(
        stdout.trim(),
        format!("acidburn {}", env!("CARGO_PKG_VERSION"))
    );
}
