use crate::model::{BootBackendType, InstalledUki, UkiArtifact, UkiManifest};
use anyhow::{bail, Context, Result};
use log::{info, warn};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Deploys a validated UKI artifact to the ESP with durability and fallback guarantees.
///
/// 1. If an existing UKI is present, preserves it as a `.prev.efi` fallback slot.
/// 2. Stages write to `.tmp` file and calls `sync_all()` before rename.
/// 3. Renames staging file to final `linux-<version>.efi`.
/// 4. Syncs the parent directory to commit directory entries on FAT32.
/// 5. Writes `<uki>.manifest.json` sidecar documenting provenance and ownership.
pub fn install_uki_to_esp(
    artifact: &UkiArtifact,
    output_dir: &Path,
    backend: BootBackendType,
    keep_backup: bool,
) -> Result<InstalledUki> {
    install_to_esp(artifact, output_dir, backend, keep_backup, true)
}

pub(crate) fn install_new_uki_to_esp(
    artifact: &UkiArtifact,
    output_dir: &Path,
    backend: BootBackendType,
) -> Result<InstalledUki> {
    install_to_esp(artifact, output_dir, backend, false, false)
}

fn install_to_esp(
    artifact: &UkiArtifact,
    output_dir: &Path,
    backend: BootBackendType,
    keep_backup: bool,
    replace: bool,
) -> Result<InstalledUki> {
    fs::create_dir_all(output_dir).with_context(|| {
        format!(
            "failed creating destination directory {}",
            output_dir.display()
        )
    })?;

    let final_uki_name = format!("linux-{}.efi", artifact.kernel_version);
    let final_uki_path = output_dir.join(&final_uki_name);
    let backup_path = output_dir.join(format!("linux-{}.prev.efi", artifact.kernel_version));
    let manifest_path = output_dir.join(format!(
        "linux-{}.efi.manifest.json",
        artifact.kernel_version
    ));

    // Preserve previous working UKI as backup slot before overwriting
    let mut has_backup = false;
    if final_uki_path.exists() && keep_backup {
        info!(
            "Preserving existing UKI as fallback slot -> {}",
            backup_path.display()
        );
        let src_metadata = fs::metadata(&final_uki_path).with_context(|| {
            format!(
                "failed reading metadata of existing UKI {}",
                final_uki_path.display()
            )
        })?;
        let src_len = src_metadata.len();

        let bytes_copied = fs::copy(&final_uki_path, &backup_path).with_context(|| {
            format!(
                "failed creating backup slot at {} before replacing {}",
                backup_path.display(),
                final_uki_path.display()
            )
        })?;

        if bytes_copied != src_len {
            let _ = fs::remove_file(&backup_path);
            bail!(
                "backup copy incomplete for {}: wrote {bytes_copied} bytes, expected {src_len} bytes",
                final_uki_path.display()
            );
        }

        let b_file = File::open(&backup_path).with_context(|| {
            format!(
                "failed opening backup file {} for sync",
                backup_path.display()
            )
        })?;
        b_file
            .sync_all()
            .with_context(|| format!("fsync failed on backup slot {}", backup_path.display()))?;

        has_backup = true;
    }

    // Stage write to hidden temporary sibling file on the same filesystem
    let staging_path = output_dir.join(format!(".{final_uki_name}.staging"));
    if staging_path.exists() {
        let _ = fs::remove_file(&staging_path);
    }

    // Copy artifact bytes to staging
    {
        let mut reader = File::open(&artifact.path)
            .with_context(|| format!("failed reading artifact {}", artifact.path.display()))?;
        let mut writer = File::create(&staging_path)
            .with_context(|| format!("failed creating staging file {}", staging_path.display()))?;

        std::io::copy(&mut reader, &mut writer)?;

        // Ensure all bytes and file allocation metadata are committed to physical storage
        writer
            .sync_all()
            .with_context(|| format!("fsync failed on {}", staging_path.display()))?;
    }

    // Atomically rename staging file to final target
    let published = if replace {
        fs::rename(&staging_path, &final_uki_path)
    } else {
        // Linux FAT supports RENAME_NOREPLACE: an update can never clobber an
        // established image even if the file appeared after preflight.
        use nix::fcntl::{renameat2, RenameFlags};
        renameat2(
            None,
            &staging_path,
            None,
            &final_uki_path,
            RenameFlags::RENAME_NOREPLACE,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e as i32))
    };
    if let Err(error) = published {
        let _ = fs::remove_file(&staging_path);
        return Err(error).with_context(|| {
            format!(
                "failed atomic installation rename {} -> {}",
                staging_path.display(),
                final_uki_path.display()
            )
        });
    }

    // Commit directory entry on FAT32
    sync_directory_entry(output_dir)?;

    // Record sidecar provenance manifest
    let manifest = UkiManifest::new(
        &artifact.kernel_version,
        &artifact.sha256,
        &artifact.cmdline_hash,
        backend,
        artifact.flavor.clone(),
    );

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .context("failed serializing UKI provenance manifest")?;

    let mut m_file = if replace {
        File::create(&manifest_path)
    } else {
        File::create_new(&manifest_path)
    }
    .with_context(|| format!("failed creating manifest {}", manifest_path.display()))?;
    m_file.write_all(manifest_json.as_bytes())?;
    m_file
        .sync_all()
        .with_context(|| format!("fsync failed on manifest {}", manifest_path.display()))?;

    info!(
        "Successfully installed UKI: {} (sha256: {}...)",
        final_uki_path.display(),
        &artifact.sha256[..12.min(artifact.sha256.len())]
    );

    Ok(InstalledUki {
        kernel_version: artifact.kernel_version.clone(),
        path: final_uki_path,
        manifest_path,
        manifest: Some(manifest),
        has_backup_slot: has_backup,
        backup_slot_path: backup_path,
    })
}

/// Discovers all installed UKIs in the target output directory and reads their provenance.
pub fn list_installed_ukis(output_dir: &Path) -> Result<Vec<InstalledUki>> {
    let mut installed = Vec::new();
    if !output_dir.exists() {
        return Ok(installed);
    }

    for entry in fs::read_dir(output_dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        // Match primary UKIs: linux-<version>.efi (ignoring .prev.efi, .tmp, .staging)
        if !name.starts_with("linux-") || !name.ends_with(".efi") || name.ends_with(".prev.efi") {
            continue;
        }

        let version = name
            .strip_prefix("linux-")
            .and_then(|s| s.strip_suffix(".efi"))
            .unwrap_or_default()
            .to_string();

        let manifest_path = output_dir.join(format!("{name}.manifest.json"));
        let manifest = if manifest_path.exists() {
            fs::read_to_string(&manifest_path)
                .ok()
                .and_then(|text| serde_json::from_str::<UkiManifest>(&text).ok())
        } else {
            None
        };

        let backup_slot_path = output_dir.join(format!("linux-{version}.prev.efi"));
        let has_backup_slot = backup_slot_path.exists();

        installed.push(InstalledUki {
            kernel_version: version,
            path,
            manifest_path,
            manifest,
            has_backup_slot,
            backup_slot_path,
        });
    }

    installed.sort_by(|a, b| b.kernel_version.cmp(&a.kernel_version));
    Ok(installed)
}

/// Safely prunes stale RustyUKI-managed artifacts without touching foreign UKIs or running kernels.
pub fn prune_stale_ukis(
    output_dir: &Path,
    active_kernel_versions: &[String],
    running_kernel_version: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    let installed = list_installed_ukis(output_dir)?;

    for uki in installed {
        // Never prune the currently running kernel
        if let Some(running) = running_kernel_version {
            if uki.kernel_version == running {
                continue;
            }
        }

        // If kernel is still installed in OS, do not prune
        if active_kernel_versions
            .iter()
            .any(|v| v == &uki.kernel_version)
        {
            continue;
        }

        // OWNERSHIP SAFETY: Only delete if manifest confirms RustyUKI provenance!
        if uki.manifest.is_none() {
            warn!(
                "Skipping foreign or unmanaged UKI without manifest: {}",
                uki.path.display()
            );
            continue;
        }

        info!("Pruning stale RustyUKI image: {}", uki.path.display());
        if let Err(err) = fs::remove_file(&uki.path) {
            warn!("Failed removing {}: {err}", uki.path.display());
        } else {
            removed.push(uki.path.clone());
        }

        // Remove manifest
        if uki.manifest_path.exists() {
            let _ = fs::remove_file(&uki.manifest_path);
        }

        // Remove backup slot if present
        if uki.has_backup_slot && uki.backup_slot_path.exists() {
            let _ = fs::remove_file(&uki.backup_slot_path);
        }
    }

    Ok(removed)
}

/// Commits parent directory metadata to physical media.
///
/// On FAT32/vfat filesystems, `sync_all()` on directory descriptors may return
/// `EINVAL`, `ENOTSUP`/`EOPNOTSUPP`, or `ENOSYS`. These are treated as non-fatal
/// filesystem limitations, while true I/O errors (EIO, EPERM, EROFS, etc.) are propagated.
pub fn sync_directory_entry(dir: &Path) -> Result<()> {
    let dir_file = File::open(dir).with_context(|| {
        format!(
            "failed opening directory {} for durability sync",
            dir.display()
        )
    })?;

    if let Err(e) = dir_file.sync_all() {
        let is_unsupported = e.kind() == std::io::ErrorKind::Unsupported
            || e.raw_os_error() == Some(22)  // EINVAL
            || e.raw_os_error() == Some(95)  // ENOTSUP / EOPNOTSUPP
            || e.raw_os_error() == Some(38); // ENOSYS

        if is_unsupported {
            log::debug!(
                "Directory sync not supported by filesystem at {}: {e}",
                dir.display()
            );
        } else {
            return Err(e)
                .with_context(|| format!("directory durability sync failed on {}", dir.display()));
        }
    }

    Ok(())
}

/// Restores the previous backup slot (.prev.efi) for a kernel.
///
/// Safety & durability guarantees:
/// 1. Validates backup slot existence and reads metadata.
/// 2. Stages rollback into a temporary sibling file (`.<target>.rollback.staging`)
///    on the same filesystem so the recovery artifact is NEVER destroyed or truncated.
/// 3. Ensures staging file bytes and metadata are committed to physical media via `sync_all()`.
/// 4. Atomically renames staging file to final target slot.
/// 5. Explicitly flushes directory metadata via `sync_directory_entry()`.
/// 6. Preserves the backup slot intact so subsequent or repeated recovery attempts remain safe.
pub fn rollback_kernel_uki(output_dir: &Path, kernel_version: &str) -> Result<PathBuf> {
    let target_uki = output_dir.join(format!("linux-{kernel_version}.efi"));
    let backup_uki = output_dir.join(format!("linux-{kernel_version}.prev.efi"));

    if !backup_uki.exists() {
        bail!(
            "no rollback backup slot exists for kernel {kernel_version} at {}",
            backup_uki.display()
        );
    }

    info!(
        "Rolling back kernel {kernel_version} from {}",
        backup_uki.display()
    );

    let backup_metadata = fs::metadata(&backup_uki).with_context(|| {
        format!(
            "failed reading metadata of backup slot {}",
            backup_uki.display()
        )
    })?;
    let backup_len = backup_metadata.len();

    // Stage rollback into a temporary sibling file on the same filesystem
    // to prevent corrupting either the active slot or the backup slot if interrupted.
    let staging_path = output_dir.join(format!(".linux-{kernel_version}.rollback.staging"));
    if staging_path.exists() {
        let _ = fs::remove_file(&staging_path);
    }

    let rollback_op = (|| -> Result<()> {
        let bytes_copied = fs::copy(&backup_uki, &staging_path).with_context(|| {
            format!(
                "failed copying backup slot {} -> rollback staging {}",
                backup_uki.display(),
                staging_path.display()
            )
        })?;

        if bytes_copied != backup_len {
            bail!(
                "incomplete rollback copy: copied {bytes_copied} bytes, expected {backup_len} bytes"
            );
        }

        let stage_file = File::open(&staging_path).with_context(|| {
            format!(
                "failed opening staging file {} for sync",
                staging_path.display()
            )
        })?;
        stage_file.sync_all().with_context(|| {
            format!(
                "fsync failed on rollback staging {}",
                staging_path.display()
            )
        })?;

        fs::rename(&staging_path, &target_uki).with_context(|| {
            format!(
                "failed atomic rename from staging {} -> target {}",
                staging_path.display(),
                target_uki.display()
            )
        })?;

        sync_directory_entry(output_dir).with_context(|| {
            format!(
                "failed committing directory metadata after rollback on {}",
                output_dir.display()
            )
        })?;

        Ok(())
    })();

    if let Err(err) = rollback_op {
        if staging_path.exists() {
            let _ = fs::remove_file(&staging_path);
        }
        return Err(err);
    }

    Ok(target_uki)
}

#[cfg(test)]
mod guarded_install_tests {
    use super::*;
    use crate::model::KernelFlavor;

    #[test]
    fn new_only_preserves_existing_path_and_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("EFI/Linux");
        let source = tmp.path().join("new.efi");
        fs::create_dir_all(&output).unwrap();
        fs::write(&source, b"new image").unwrap();
        let prior = output.join("linux-6.12.1.efi");
        let prior_manifest = output.join("linux-6.12.1.efi.manifest.json");
        fs::write(&prior, b"known-good image").unwrap();
        fs::write(&prior_manifest, b"known-good manifest").unwrap();
        let mut artifact = UkiArtifact {
            kernel_version: "6.12.1".to_owned(),
            path: source,
            sha256: "test".to_owned(),
            size_bytes: 9,
            cmdline_hash: "test".to_owned(),
            flavor: KernelFlavor::Generic,
        };

        assert!(install_new_uki_to_esp(&artifact, &output, BootBackendType::Direct).is_err());
        assert_eq!(fs::read(&prior).unwrap(), b"known-good image");
        assert_eq!(fs::read(&prior_manifest).unwrap(), b"known-good manifest");
        assert!(!output.join(".linux-6.12.1.efi.staging").exists());

        artifact.kernel_version = "6.12.2".to_owned();
        let installed =
            install_new_uki_to_esp(&artifact, &output, BootBackendType::SystemdBoot).unwrap();
        assert_eq!(fs::read(&installed.path).unwrap(), b"new image");
        assert_eq!(fs::read(&prior).unwrap(), b"known-good image");
        assert_eq!(fs::read(&prior_manifest).unwrap(), b"known-good manifest");
    }
}
