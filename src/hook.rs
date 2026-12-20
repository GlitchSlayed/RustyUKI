use crate::assessment::render_boot_confirm_service;
use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Installs the kernel-install plugin into the system.
pub fn install_kernel_update_hook(binary: &Path, config: &Path, plugin_path: &Path) -> Result<()> {
    let parent = plugin_path.parent().with_context(|| {
        format!(
            "kernel-install plugin path has no parent: {}",
            plugin_path.display()
        )
    })?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed creating plugin directory {}", parent.display()))?;

    let script = render_kernel_install_plugin(binary, config)?;
    fs::write(plugin_path, script)
        .with_context(|| format!("failed writing plugin {}", plugin_path.display()))?;

    let mut perms = fs::metadata(plugin_path)
        .with_context(|| format!("failed stat {}", plugin_path.display()))?
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(plugin_path, perms)
        .with_context(|| format!("failed chmod +x {}", plugin_path.display()))?;

    Ok(())
}

/// Renders the bash plugin script for kernel-install.
pub fn render_kernel_install_plugin(binary: &Path, config: &Path) -> Result<String> {
    render_plugin(
        binary,
        config,
        Path::new("/var/lib/uki-build/pending-failures"),
    )
}

fn render_plugin(binary: &Path, config: &Path, state: &Path) -> Result<String> {
    fn shell_path(path: &Path) -> Result<String> {
        let value = path
            .to_str()
            .with_context(|| format!("hook path is non-UTF8: {}", path.display()))?;
        Ok(format!("'{}'", value.replace('\'', "'\\''")))
    }

    let bin = shell_path(binary)?;
    let config = shell_path(config)?;
    let state = shell_path(state)?;
    Ok(include_str!("../packaging/90-rustyuki.install")
        .replacen(
            "RUSTYUKI_BIN=/usr/bin/rustyuki",
            &format!("RUSTYUKI_BIN={bin}"),
            1,
        )
        .replacen(
            "RUSTYUKI_CONFIG=/etc/rustyuki/config.toml",
            &format!("RUSTYUKI_CONFIG={config}"),
            1,
        )
        .replacen(
            "STATE_DIR=/var/lib/uki-build/pending-failures",
            &format!("STATE_DIR={state}"),
            1,
        ))
}

/// Installs the systemd boot confirmation service unit.
pub fn install_boot_confirm_service(unit_path: &Path, binary: &Path) -> Result<()> {
    let parent = unit_path.parent().with_context(|| {
        format!(
            "systemd unit path has no parent directory: {}",
            unit_path.display()
        )
    })?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed creating unit directory {}", parent.display()))?;

    let unit = render_boot_confirm_service(binary)?;
    fs::write(unit_path, unit)
        .with_context(|| format!("failed writing unit {}", unit_path.display()))?;

    let mut perms = fs::metadata(unit_path)
        .with_context(|| format!("failed stat {}", unit_path.display()))?
        .permissions();
    perms.set_mode(0o644);
    fs::set_permissions(unit_path, perms)
        .with_context(|| format!("failed chmod 0644 {}", unit_path.display()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{render_boot_confirm_service, render_kernel_install_plugin};
    use std::path::Path;

    #[test]
    fn plugin_contains_failure_registry_and_config() {
        let script = render_kernel_install_plugin(
            Path::new("/usr/local/bin/rustyuki"),
            Path::new("/etc/uki/uki.conf"),
        )
        .unwrap();

        assert!(script.contains("pending-failures"));
        assert!(script.contains("--config \"$RUSTYUKI_CONFIG\""));
        assert!(script.contains("KERNEL_VER"));
        assert!(script.contains("kernel-update --kernel-version"));
    }

    #[test]
    fn hook_executes_exact_args_preserves_failure_and_never_prunes() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("binary's path");
        let config = tmp.path().join("test config");
        let log = tmp.path().join("calls");
        let state = tmp.path().join("pending failures");
        let script = tmp.path().join("90-rustyuki.install");
        fs::write(
            &binary,
            "#!/bin/bash\nprintf '%s\\n' \"$@\" > \"$LOG\"\nexit \"$EXIT\"\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&config, "").unwrap();
        fs::write(
            &script,
            super::render_plugin(&binary, &config, &state).unwrap(),
        )
        .unwrap();
        let run = |args: &[&str], status: &str| {
            Command::new("bash")
                .arg(&script)
                .args(args)
                .env("LOG", &log)
                .env("EXIT", status)
                .output()
                .unwrap()
        };

        let failed = run(&["add", "6.12.2"], "42");
        assert_eq!(failed.status.code(), Some(42));
        let marker = state.join("6.12.2.failed");
        assert!(marker.is_file());
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            format!(
                "--config\n{}\nkernel-update\n--kernel-version\n6.12.2\n",
                config.display()
            ),
        );
        fs::remove_file(&log).unwrap();
        assert!(run(&["remove", "6.12.2"], "42").status.success());
        assert!(!log.exists());
        assert!(marker.is_file());
        assert!(!run(&["add", "../not-a-kernel"], "0").status.success());
        assert!(!log.exists());
        assert!(run(&["add", "6.12.2"], "0").status.success());
        assert!(!marker.exists());
    }

    #[test]
    fn boot_confirm_service_has_safe_ordering() {
        let service = render_boot_confirm_service(Path::new("/usr/local/bin/rustyuki")).unwrap();
        assert!(service.contains("After=multi-user.target"));
        assert!(!service.contains("Before=network.target"));
    }
}
