use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::pipeline::schema::RawInputSpec;

/// Open a buffered reader for an input file path.
pub(crate) fn open_reader(path: &Path) -> Result<Box<dyn BufRead>> {
    let file = File::open(path)
        .with_context(|| format!("failed to open input file {}", path.display()))?;
    Ok(Box::new(BufReader::new(file)))
}

/// Load and validate the checked-in raw input manifest.
pub(crate) fn load_input_specs(path: &Path) -> Result<Vec<RawInputSpec>> {
    let file =
        File::open(path).with_context(|| format!("failed to open manifest {}", path.display()))?;
    let mut specs: Vec<RawInputSpec> = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("failed to parse manifest {}", path.display()))?;

    for spec in &mut specs {
        if let Some(digest) = spec.archive_sha256.as_mut() {
            *digest = normalize_sha256_digest(digest).with_context(|| {
                format!(
                    "invalid archive_sha256 for input {} in {}",
                    spec.input_name,
                    path.display()
                )
            })?;
        }
    }

    Ok(specs)
}

/// Verify that each named external tool is installed and executable.
pub(crate) fn ensure_tools_available(tools: &[&str]) -> Result<()> {
    let mut missing = Vec::new();

    for tool in tools {
        let status = Command::new(tool)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        match status {
            Ok(status) if status.success() => {}
            _ => missing.push((*tool).to_owned()),
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        bail!("missing required external tools: {}", missing.join(", "))
    }
}

/// Verify that the GitHub CLI is installed and has a working authenticated session.
pub(crate) fn ensure_gh_authenticated(gh_bin: &Path) -> Result<()> {
    let version_status = Command::new(gh_bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("failed to execute GitHub CLI {}", gh_bin.display()))?;
    if !version_status.success() {
        bail!("GitHub CLI {} is not available", gh_bin.display());
    }

    let output = Command::new(gh_bin)
        .arg("auth")
        .arg("status")
        .output()
        .with_context(|| format!("failed to execute {} auth status", gh_bin.display()))?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let details = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    bail!(
        "gh auth status failed for {}: {}",
        gh_bin.display(),
        details
    );
}

/// Verify a file's SHA-256 digest when the manifest pins one.
pub(crate) fn verify_archive_digest(path: &Path, expected_sha256: Option<&str>) -> Result<()> {
    let Some(expected_sha256) = expected_sha256 else {
        return Ok(());
    };

    let expected_sha256 = normalize_sha256_digest(expected_sha256)?;
    let actual_sha256 = sha256sum_file(path)?;
    if actual_sha256 != expected_sha256 {
        bail!(
            "archive digest mismatch for {}: expected {} got {}",
            path.display(),
            expected_sha256,
            actual_sha256
        );
    }

    Ok(())
}

/// Normalize a URL-like string into a lowercase hostname without userinfo, port, or trailing dot.
pub(crate) fn normalize_url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let after_scheme = match trimmed.split_once("://") {
        Some((_, remainder)) => remainder,
        None => trimmed,
    };

    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty() {
        return None;
    }

    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host_part)| host_part)
        .unwrap_or(authority);

    let host = if let Some(remainder) = host_port.strip_prefix('[') {
        remainder.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };

    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

/// Write a JSON artifact under an input namespace directory, skipping existing files when requested.
pub(crate) fn write_input_scoped_json<T: Serialize>(
    output_dir: &Path,
    input_name: &str,
    record_name: &str,
    value: &T,
    overwrite: bool,
) -> Result<bool> {
    let package_dir = output_dir.join(input_name);
    fs::create_dir_all(&package_dir).with_context(|| {
        format!(
            "failed to create output directory {}",
            package_dir.display()
        )
    })?;

    let output_path = package_dir.join(format!("{record_name}.json"));
    if output_path.exists() && !overwrite {
        return Ok(false);
    }

    write_json_atomic(&output_path, value)?;

    Ok(true)
}

/// Serialize a JSON value atomically to the requested output path.
pub(crate) fn write_json_atomic<T: Serialize>(output_path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory {}", parent.display()))?;
    }

    let tmp_path = temp_path_for(output_path)?;
    let mut file = File::create(&tmp_path)
        .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
    serde_json::to_writer_pretty(&mut file, value)
        .with_context(|| format!("failed to serialize JSON for {}", output_path.display()))?;
    file.write_all(b"\n")?;
    file.sync_all()?;

    fs::rename(&tmp_path, output_path).with_context(|| {
        format!(
            "failed to move temp file {} into {}",
            tmp_path.display(),
            output_path.display()
        )
    })?;

    Ok(())
}

/// Return the hidden temporary sibling path used for atomic writes.
pub(crate) fn temp_path_for(output_path: &Path) -> Result<PathBuf> {
    let file_name = output_path
        .file_name()
        .and_then(OsStr::to_str)
        .context("output path is missing a file name")?;
    Ok(output_path.with_file_name(format!(".{file_name}.tmp")))
}

fn sha256sum_file(path: &Path) -> Result<String> {
    let output = Command::new("sha256sum")
        .arg(path)
        .output()
        .with_context(|| format!("failed to execute sha256sum for {}", path.display()))?;

    if !output.status.success() {
        bail!(
            "sha256sum failed for {} with status {}",
            path.display(),
            output.status
        );
    }

    let stdout =
        String::from_utf8(output.stdout).context("sha256sum emitted invalid UTF-8 output")?;
    let digest = stdout
        .split_whitespace()
        .next()
        .context("sha256sum output did not include a digest")?;

    normalize_sha256_digest(digest).with_context(|| {
        format!(
            "sha256sum produced an invalid digest for {}",
            path.display()
        )
    })
}

fn normalize_sha256_digest(digest: &str) -> Result<String> {
    let normalized = digest.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("expected 64 lowercase or uppercase hexadecimal characters");
    }

    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    #[test]
    fn loads_manifest_specs() {
        let temp_dir = tempdir().unwrap();
        let manifest_path = temp_dir.path().join("pipeline/inputs.json");
        fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        fs::write(
            &manifest_path,
            r#"
[
  {
    "input_name": "ubuntu-jammy",
    "url": "https://archive.ubuntu.com/example",
    "archive_file": "ubuntu-jammy-packages.gz",
    "extracted_file": "ubuntu-jammy-packages",
    "archive_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
  }
]
"#,
        )
        .unwrap();

        let specs = load_input_specs(&manifest_path).unwrap();
        assert_eq!(
            specs,
            vec![RawInputSpec {
                input_name: "ubuntu-jammy".to_owned(),
                url: "https://archive.ubuntu.com/example".to_owned(),
                archive_file: "ubuntu-jammy-packages.gz".to_owned(),
                extracted_file: "ubuntu-jammy-packages".to_owned(),
                archive_sha256: Some(
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()
                ),
            }]
        );
    }

    #[test]
    fn rejects_invalid_archive_digest_in_manifest() {
        let temp_dir = tempdir().unwrap();
        let manifest_path = temp_dir.path().join("pipeline/inputs.json");
        fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        fs::write(
            &manifest_path,
            r#"
[
  {
    "input_name": "ubuntu-jammy",
    "url": "https://archive.ubuntu.com/example",
    "archive_file": "ubuntu-jammy-packages.gz",
    "extracted_file": "ubuntu-jammy-packages",
    "archive_sha256": "not-a-sha256"
  }
]
"#,
        )
        .unwrap();

        let error = load_input_specs(&manifest_path).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid archive_sha256 for input ubuntu-jammy")
        );
    }

    #[test]
    fn verifies_archive_digest_after_download() {
        let temp_dir = tempdir().unwrap();
        let archive_path = temp_dir.path().join("sample-packages.gz");
        fs::write(&archive_path, b"abc").unwrap();

        verify_archive_digest(
            &archive_path,
            Some("BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"),
        )
        .unwrap();

        let error = verify_archive_digest(
            &archive_path,
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("archive digest mismatch"));
    }

    #[test]
    fn temp_path_uses_hidden_tmp_file_name() {
        let path = Path::new("/tmp/demo-file.json");
        let tmp_path = temp_path_for(path).unwrap();
        assert_eq!(tmp_path, Path::new("/tmp/.demo-file.json.tmp"));
    }

    #[test]
    fn normalizes_common_url_hosts() {
        assert_eq!(
            normalize_url_host("https://GitHub.com/owner/repo"),
            Some("github.com".to_owned())
        );
        assert_eq!(
            normalize_url_host("https://user@example.com:8443/path"),
            Some("example.com".to_owned())
        );
        assert_eq!(
            normalize_url_host("http://sourceforge.net/projects/acpid2/"),
            Some("sourceforge.net".to_owned())
        );
        assert_eq!(normalize_url_host(""), None);
        assert_eq!(normalize_url_host("https:///broken"), None);
    }
}
