use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::pipeline::common::{ensure_tools_available, load_input_specs, temp_path_for};

/// Extract compressed package archives into plain Packages files.
pub(crate) fn run(
    manifest: &Path,
    input_dir: &Path,
    output_dir: &Path,
    overwrite: bool,
) -> Result<()> {
    ensure_tools_available(&["gzip"])?;
    let specs = load_input_specs(manifest)?;
    let mut extracted = 0usize;
    let mut skipped = 0usize;

    for spec in specs {
        let archive_path = input_dir.join(&spec.archive_file);
        if !archive_path.exists() {
            bail!("missing archive input {}", archive_path.display());
        }

        let output_path = output_dir.join(&spec.extracted_file);
        if output_path.exists() && !overwrite {
            skipped += 1;
            continue;
        }

        fs::create_dir_all(output_dir).with_context(|| {
            format!(
                "failed to create raw extraction directory {}",
                output_dir.display()
            )
        })?;

        let tmp_path = temp_path_for(&output_path)?;
        let temp_file = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;

        let status = Command::new("gzip")
            .arg("-dc")
            .arg(&archive_path)
            .stdout(Stdio::from(temp_file))
            .status()
            .with_context(|| format!("failed to execute gzip for {}", archive_path.display()))?;

        if !status.success() {
            let _ = fs::remove_file(&tmp_path);
            bail!(
                "gzip failed for {} with status {}",
                archive_path.display(),
                status
            );
        }

        fs::rename(&tmp_path, &output_path).with_context(|| {
            format!(
                "failed to move temp file {} into {}",
                tmp_path.display(),
                output_path.display()
            )
        })?;

        extracted += 1;
    }

    println!(
        "manifest={} extracted={} skipped={} output_dir={}",
        manifest.display(),
        extracted,
        skipped,
        output_dir.display()
    );

    Ok(())
}
