use std::path::Path;

use anyhow::Result;

use crate::pipeline::common::load_input_specs;
use crate::pipeline::{
    analyze_homepage_domains, analyze_responsive_stewards, check_prerequisites,
    classify_known_responsive_stewards, extract_raw_inputs, fetch_raw_inputs, ingest_packages,
    inspect_github_owner_profiles, normalize_github_homepages,
};

/// Run the current end-to-end PkgPulse pipeline with bounded owner-analysis stages.
pub(crate) fn run(
    manifest: &Path,
    raw_archives_dir: &Path,
    raw_extractions_dir: &Path,
    package_output_dir: &Path,
    homepage_domain_summary: &Path,
    github_homepage_output_dir: &Path,
    responsive_steward_registry: &Path,
    known_responsive_steward_output_dir: &Path,
    llm_responsive_steward_output_dir: &Path,
    github_owner_profile_output_dir: &Path,
    gh_bin: &Path,
    codex_bin: &Path,
    codex_model: &str,
    codex_reasoning_effort: &str,
    responsive_steward_max_owners: usize,
    responsive_steward_batch_size: usize,
    owner_profile_max_owners: usize,
    overwrite: bool,
) -> Result<()> {
    check_prerequisites::run()?;

    fetch_raw_inputs::run(manifest, raw_archives_dir, overwrite)?;
    extract_raw_inputs::run(manifest, raw_archives_dir, raw_extractions_dir, overwrite)?;

    let input_specs = load_input_specs(manifest)?;
    for spec in &input_specs {
        let extracted_input_path = raw_extractions_dir.join(&spec.extracted_file);
        ingest_packages::run(
            &extracted_input_path,
            Some(spec.input_name.as_str()),
            package_output_dir,
            overwrite,
        )?;
    }

    analyze_homepage_domains::run(package_output_dir, homepage_domain_summary)?;
    normalize_github_homepages::run(package_output_dir, github_homepage_output_dir, overwrite)?;
    classify_known_responsive_stewards::run(
        github_homepage_output_dir,
        responsive_steward_registry,
        known_responsive_steward_output_dir,
        overwrite,
    )?;
    analyze_responsive_stewards::run(
        known_responsive_steward_output_dir,
        responsive_steward_registry,
        llm_responsive_steward_output_dir,
        Some(responsive_steward_max_owners),
        responsive_steward_batch_size,
        codex_bin,
        codex_model,
        codex_reasoning_effort,
        false,
        overwrite,
    )?;
    inspect_github_owner_profiles::run(
        llm_responsive_steward_output_dir,
        github_owner_profile_output_dir,
        gh_bin,
        Some(owner_profile_max_owners),
        overwrite,
    )?;

    Ok(())
}
