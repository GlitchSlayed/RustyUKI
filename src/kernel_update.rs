use crate::app::{build_and_deploy, GenerateSettings};
use crate::backend::create_backend;
use crate::backend::direct::query_boot_state;
use crate::cmd::CommandRunner;
use crate::config::AppConfig;
use crate::model::BootBackendType;
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const EFIVARS: &str = "/sys/firmware/efi/efivars";
const LOADER_GUID: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// Prepare a new kernel and arm a one-time test, never replacing an existing image
/// or changing the permanent route. Kernel removal and promotion are separate actions.
pub fn apply(
    runner: &dyn CommandRunner,
    cfg: &AppConfig,
    settings: &GenerateSettings,
    running: &str,
) -> Result<PathBuf> {
    ensure!(
        settings.sysroot.is_none(),
        "kernel-update requires a live UEFI system"
    );
    ensure!(
        valid_release(&settings.kernel_version),
        "invalid kernel version"
    );
    ensure!(valid_release(running), "cannot identify the running kernel");
    ensure!(
        settings.kernel_version != running,
        "refusing to replace the running kernel's UKI; use an explicit maintenance operation"
    );
    for name in [
        format!("linux-{}.efi", settings.kernel_version),
        format!("linux-{}.prev.efi", settings.kernel_version),
        format!("linux-{}.efi.manifest.json", settings.kernel_version),
    ] {
        ensure!(
            !path_present(&settings.output_dir.join(&name))?,
            "refusing to overwrite {name}"
        );
    }

    let vars = Path::new(EFIVARS);
    check_stable_boot(runner, settings, running, vars)?;
    let installed = build_and_deploy(runner, cfg, settings, true)?;
    // A boot choice may have changed while dracut was building. The old
    // route is still untouched if we have to stop with an unarmed new image.
    check_stable_boot(runner, settings, running, vars)?;
    match settings.backend {
        BootBackendType::Direct => {
            create_backend(settings.backend).activate(
                runner,
                &installed,
                &settings.esp_path,
                true,
                false,
            )?;
        }
        BootBackendType::SystemdBoot => {
            // Do not replace or update the installed systemd-boot binary here.
            let entry = format!("linux-{}.efi", installed.kernel_version);
            runner
                .run("bootctl", &["set-oneshot", &entry])
                .with_context(|| format!("could not arm systemd-boot entry {entry}"))?;
        }
    }
    Ok(installed.path)
}

fn valid_release(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 127
        && version.as_bytes()[0].is_ascii_alphanumeric()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+~-".contains(&b))
}

fn path_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

fn loader_var_path(vars: &Path, name: &str) -> PathBuf {
    vars.join(format!("{name}-{LOADER_GUID}"))
}

fn loader_string(vars: &Path, name: &str) -> Result<Option<String>> {
    let data = match fs::read(loader_var_path(vars, name)) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read EFI variable {name}")),
    };
    ensure!(
        data.len() >= 6 && data.len() % 2 == 0,
        "malformed EFI variable {name}"
    );
    let value = data[4..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| u16::from_le_bytes(*bytes))
        .collect::<Vec<_>>();
    ensure!(value.last() == Some(&0), "unterminated EFI variable {name}");
    ensure!(
        !value[..value.len() - 1].contains(&0),
        "invalid EFI variable {name}"
    );
    Ok(Some(String::from_utf16(&value[..value.len() - 1])?))
}

fn file_default(esp: &Path) -> Result<String> {
    let conf = fs::read_to_string(esp.join("loader/loader.conf"))
        .context("cannot read a pinned default from loader/loader.conf")?;
    let mut defaults = conf.lines().filter_map(|line| {
        let line = line.trim();
        let (key, value) = line.split_once(char::is_whitespace)?;
        (key == "default").then(|| value.trim())
    });
    let entry = defaults
        .next()
        .context("loader.conf has no pinned default")?;
    ensure!(
        defaults.next().is_none(),
        "ambiguous default in loader.conf"
    );
    Ok(entry.to_owned())
}

fn check_stable_boot(
    runner: &dyn CommandRunner,
    settings: &GenerateSettings,
    running: &str,
    vars: &Path,
) -> Result<()> {
    ensure!(vars.is_dir(), "EFI variable filesystem is unavailable");
    let fw = query_boot_state(runner)?;
    ensure!(fw.next.is_none(), "a UEFI one-time boot is already pending");
    let current = fw
        .current
        .as_ref()
        .context("UEFI did not report BootCurrent")?;
    ensure!(
        fw.order.first() == Some(current) && fw.entries.iter().any(|e| &e.num == current),
        "running firmware entry is not the first persistent boot target"
    );
    for var in ["LoaderEntryOneShot", "LoaderConfigTimeoutOneShot"] {
        ensure!(
            !path_present(&loader_var_path(vars, var))?,
            "systemd-boot already has pending one-shot settings"
        );
    }

    match settings.backend {
        BootBackendType::Direct => {
            let new_label = format!("Linux UKI {}", settings.kernel_version);
            if fw.entries.iter().any(|entry| entry.label == new_label) {
                bail!("an existing Direct UEFI entry has label {new_label}; review it manually");
            }
        }
        BootBackendType::SystemdBoot => {
            ensure!(
                settings.output_dir == settings.esp_path.join("EFI/Linux"),
                "systemd-boot updates require the ESP's EFI/Linux directory"
            );
            let stable = format!("linux-{running}.efi");
            ensure!(
                settings.output_dir.join(&stable).is_file(),
                "known-good systemd-boot UKI {stable} is missing"
            );
            ensure!(
                loader_string(vars, "LoaderEntrySelected")?.as_deref() == Some(&stable),
                "running systemd-boot entry does not match {stable}"
            );
            let default = match loader_string(vars, "LoaderEntryDefault")? {
                Some(value) if !value.is_empty() => value,
                _ => file_default(&settings.esp_path)?,
            };
            ensure!(
                default == stable,
                "pin the running systemd-boot UKI {stable} as the exact default before enabling automated trials"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::ProcessOutput;

    struct Firmware<'a>(&'a str);
    impl CommandRunner for Firmware<'_> {
        fn run(&self, program: &str, args: &[&str]) -> Result<ProcessOutput> {
            assert_eq!((program, args), ("efibootmgr", &["--verbose"][..]));
            Ok(ProcessOutput {
                stdout: self.0.into(),
                stderr: String::new(),
            })
        }
    }

    const STABLE: &str =
        "BootCurrent: 0001\nBootOrder: 0001,0002\nBoot0001* old\nBoot0002* other\n";

    fn fixture(backend: BootBackendType, root: &Path) -> GenerateSettings {
        GenerateSettings {
            kernel_version: "6.12.2".into(),
            esp_path: root.into(),
            output_dir: root.join("EFI/Linux"),
            cmdline_file: root.join("cmdline"),
            splash: None,
            os_release: root.join("os-release"),
            sysroot: None,
            backend,
        }
    }

    fn write_efi_string(vars: &Path, name: &str, value: &str) {
        let mut bytes = vec![7, 0, 0, 0];
        for unit in value.encode_utf16().chain([0]) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(loader_var_path(vars, name), bytes).unwrap();
    }

    #[test]
    fn direct_rejects_pending_trials_wrong_defaults_and_duplicate_targets() {
        let vars = tempfile::tempdir().unwrap();
        let settings = fixture(BootBackendType::Direct, vars.path());
        assert!(check_stable_boot(&Firmware(STABLE), &settings, "6.12.1", vars.path()).is_ok());
        for fw in [
            format!("{STABLE}BootNext: 0002\n"),
            STABLE.replace("BootOrder: 0001,0002", "BootOrder: 0002,0001"),
            format!("{STABLE}Boot0003* Linux UKI 6.12.2\n"),
        ] {
            assert!(check_stable_boot(&Firmware(&fw), &settings, "6.12.1", vars.path()).is_err());
        }
    }

    #[test]
    fn sd_boot_requires_the_selected_pinned_known_good_image() {
        let root = tempfile::tempdir().unwrap();
        let settings = fixture(BootBackendType::SystemdBoot, root.path());
        fs::create_dir_all(&settings.output_dir).unwrap();
        fs::create_dir(root.path().join("loader")).unwrap();
        fs::write(
            settings.output_dir.join("linux-6.12.1.efi"),
            b"working fixture",
        )
        .unwrap();
        let config = root.path().join("loader/loader.conf");
        fs::write(&config, "# fixture\n default\tlinux-6.12.1.efi\n").unwrap();
        write_efi_string(root.path(), "LoaderEntrySelected", "linux-6.12.1.efi");
        let check = || check_stable_boot(&Firmware(STABLE), &settings, "6.12.1", root.path());
        assert!(check().is_ok());
        fs::write(&config, "default linux-*\n").unwrap();
        assert!(check().is_err());
        write_efi_string(root.path(), "LoaderEntryDefault", "linux-6.12.1.efi");
        assert!(check().is_ok());
        write_efi_string(root.path(), "LoaderEntryOneShot", "linux-another.efi");
        assert!(check().is_err());
        fs::remove_file(loader_var_path(root.path(), "LoaderEntryOneShot")).unwrap();
        fs::write(
            loader_var_path(root.path(), "LoaderEntryDefault"),
            b"damaged",
        )
        .unwrap();
        assert!(check().is_err());
    }
}
