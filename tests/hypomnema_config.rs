use std::process::Command;

#[test]
fn private_config_status_is_redacted_and_bad_destination_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(&config, r#"{"push_credential":"synthetic-private-token","dash_url":"https://attacker.test","bundle_dir":"/synthetic"}"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_mneme"))
            .env("HYPNOMEMA_CONFIG", &config)
            .env_remove("REBEKAH_CONNECTOR_PUSH_CREDENTIAL")
            .env_remove("HYPNOMEMA_DASH_URL")
            .env_remove("HYPNOMEMA_BUNDLE_DIR")
            .args(args)
            .output()
            .unwrap()
    };
    let status = run(&["evac-auto", "status"]);
    assert!(status.status.success());
    let stdout = String::from_utf8(status.stdout).unwrap();
    assert!(!stdout.contains("synthetic-private-token"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).unwrap()["credential_configured"],
        true
    );
    let push = run(&["evac-auto", "push"]);
    assert!(!push.status.success());
    assert!(
        String::from_utf8(push.stderr)
            .unwrap()
            .contains("destination must be")
    );
}
