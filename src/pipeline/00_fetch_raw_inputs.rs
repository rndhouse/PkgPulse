use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::pipeline::common::{
    ensure_tools_available, load_input_specs, temp_path_for, verify_archive_digest,
};

/// Download compressed package archives defined by the checked-in input manifest.
pub(crate) fn run(manifest: &Path, output_dir: &Path, overwrite: bool) -> Result<()> {
    ensure_tools_available(&["curl", "sha256sum"])?;
    let specs = load_input_specs(manifest)?;
    let mut downloaded = 0usize;
    let mut skipped = 0usize;

    for spec in specs {
        let output_path = output_dir.join(&spec.archive_file);
        if output_path.exists() && !overwrite {
            verify_archive_digest(&output_path, spec.archive_sha256.as_deref()).with_context(
                || {
                    format!(
                        "existing archive for input {} failed digest validation",
                        spec.input_name
                    )
                },
            )?;
            skipped += 1;
            continue;
        }

        fs::create_dir_all(output_dir).with_context(|| {
            format!(
                "failed to create raw archive directory {}",
                output_dir.display()
            )
        })?;

        let tmp_path = temp_path_for(&output_path)?;
        let status = Command::new("curl")
            .arg("-fL")
            .arg("--silent")
            .arg("--show-error")
            .arg("--output")
            .arg(&tmp_path)
            .arg(&spec.url)
            .status()
            .with_context(|| format!("failed to execute curl for {}", spec.url))?;

        if !status.success() {
            let _ = fs::remove_file(&tmp_path);
            bail!("curl failed for {} with status {}", spec.url, status);
        }

        if let Err(error) = verify_archive_digest(&tmp_path, spec.archive_sha256.as_deref())
            .with_context(|| {
                format!(
                    "downloaded archive for input {} failed digest validation",
                    spec.input_name
                )
            })
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }

        fs::rename(&tmp_path, &output_path).with_context(|| {
            format!(
                "failed to move temp file {} into {}",
                tmp_path.display(),
                output_path.display()
            )
        })?;

        downloaded += 1;
    }

    println!(
        "manifest={} downloaded={} skipped={} output_dir={}",
        manifest.display(),
        downloaded,
        skipped,
        output_dir.display()
    );

    Ok(())
}
