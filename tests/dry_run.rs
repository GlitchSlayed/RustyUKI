use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn dry_run_previews_writes_without_touching_files_or_running_tools() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let config = root.join("config.toml");
    let output = root.join("efi/EFI/Linux");
    let hook = root.join("90-rustyuki.install");
    let unit = root.join("rustyuki-boot-confirm.service");
    fs::create_dir_all(&output).unwrap();
    fs::write(
        &config,
        format!(
            "[uki]\nesp_path = '{}'\noutput_dir = '{}'\n[bootloader]\nbackend = 'direct'\n",
            root.join("efi").display(),
            output.display(),
        ),
    )
    .unwrap();
    let active = output.join("linux-6.0.0.efi");
    let backup = output.join("linux-6.0.0.prev.efi");
    fs::write(&active, "active").unwrap();
    fs::write(&backup, "backup").unwrap();
    let hook_path = hook.to_str().unwrap();
    for args in [
        vec!["generate", "--kernel-version", "6.0.0"],
        vec![
            "install",
            "--kernel-version",
            "6.0.0",
            "--backend",
            "direct",
        ],
        vec!["rollback", "--kernel-version", "6.0.0"],
        vec!["reconcile"],
        vec!["activate", "--kernel-version", "6.0.0", "--trial"],
        vec!["install-hook", "--plugin-path", hook_path],
        vec!["confirm"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_rustyuki"))
            .arg("--config")
            .arg(&config)
            .arg("--dry-run")
            .args(&args)
            .env("PATH", root)
            .env("RUSTYUKI_SYSTEMD_UNIT_PATH", &unit)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("Dry run:"));
    }
    assert_eq!(fs::read_to_string(active).unwrap(), "active");
    assert_eq!(fs::read_to_string(backup).unwrap(), "backup");
    assert_eq!(fs::read_dir(output).unwrap().count(), 2);
    assert!(!hook.exists());
    assert!(!unit.exists());
}

#[test]
fn global_options_are_valid_after_generation_subcommands() {
    let temp = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rustyuki"))
        .args(["generate", "--dry-run", "--backend", "direct", "--sysroot"])
        .arg(temp.path())
        .args(["--config"])
        .arg(temp.path().join("config.toml"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let preview = String::from_utf8(output.stdout).unwrap();
    assert!(preview.contains("backend direct"));
    assert!(preview.contains(temp.path().to_str().unwrap()));
}

#[test]
fn kernel_update_still_rejects_dry_run() {
    let temp = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rustyuki"))
        .arg("--config")
        .arg(temp.path().join("config.toml"))
        .args(["kernel-update", "--dry-run", "--kernel-version", "6.0.0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not support dry-run"));
}
