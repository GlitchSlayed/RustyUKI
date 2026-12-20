use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

/// Inspects and validates a generated UKI PE binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactInspection {
    pub file_size: u64,
    pub sha256: String,
    pub is_pe_binary: bool,
}

pub fn inspect_pe_artifact(path: &Path) -> Result<ArtifactInspection> {
    let mut file =
        File::open(path).with_context(|| format!("failed opening {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("failed reading metadata for {}", path.display()))?;

    let file_size = metadata.len();
    if file_size < 16 {
        bail!(
            "generated UKI {} is suspiciously small or empty ({} bytes); build may have failed",
            path.display(),
            file_size
        );
    }
    if file_size < 1024 * 1024 {
        log::warn!(
            "generated UKI {} is smaller than 1MB ({} bytes)",
            path.display(),
            file_size
        );
    }

    // Read DOS / PE header magic
    let mut header = [0u8; 2];
    file.read_exact(&mut header)
        .with_context(|| format!("failed reading header magic from {}", path.display()))?;

    // DOS magic MZ
    let is_pe_binary = &header == b"MZ";
    if !is_pe_binary {
        bail!(
            "generated artifact {} does not have valid PE executable header (expected MZ)",
            path.display()
        );
    }

    file.rewind()
        .with_context(|| format!("failed rewinding {} for SHA-256", path.display()))?;
    let sha256 = hash_open_file(file)
        .with_context(|| format!("failed hashing {} with SHA-256", path.display()))?;

    Ok(ArtifactInspection {
        file_size,
        sha256,
        is_pe_binary,
    })
}

/// Computes standard SHA-256 over all file bytes.
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("failed opening {}", path.display()))?;
    hash_open_file(file).with_context(|| format!("failed hashing {} with SHA-256", path.display()))
}

fn hash_open_file(file: File) -> Result<String> {
    use std::process::{Command, Stdio};

    // A fixed executable and open file as stdin avoid PATH and filename parsing.
    let output = Command::new("/usr/bin/sha256sum")
        .stdin(Stdio::from(file))
        .output()
        .context("failed running /usr/bin/sha256sum")?;
    if !output.status.success() {
        bail!(
            "sha256sum failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let digest = std::str::from_utf8(&output.stdout)?
        .strip_suffix("  -\n")
        .context("unexpected sha256sum output")?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid SHA-256 digest");
    }
    Ok(digest.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_known_answers_and_read_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("artifact.bin");
        std::fs::write(&path, b"").unwrap();
        assert_eq!(
            compute_file_sha256(&path).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            compute_file_sha256(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(compute_file_sha256(tmp.path()).is_err());
        assert!(compute_file_sha256(&tmp.path().join("missing")).is_err());
    }

    #[test]
    fn artifact_digest_covers_the_header_and_entire_large_payload() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("uki with spaces.efi");
        let mut data = b"MZ".to_vec();
        data.extend((0..2_000_000).map(|i| (i % 251) as u8));
        std::fs::write(&path, &data).unwrap();
        let inspect = inspect_pe_artifact(&path).unwrap();
        assert_eq!(inspect.file_size, data.len() as u64);
        assert_eq!(
            inspect.sha256,
            "dcd3e5826e7592ddd6de128b613200813a8a9f39f1974c7a8193e7bdf3c735da"
        );
    }
}
