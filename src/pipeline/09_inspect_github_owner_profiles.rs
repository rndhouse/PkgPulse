use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pipeline::common::{ensure_gh_authenticated, write_json_atomic};

/// Stage 09 inspects remaining GitHub owners and classifies them as users or organizations.
pub(crate) fn run(
    input_dir: &Path,
    output_dir: &Path,
    gh_bin: &Path,
    max_owners: Option<usize>,
    overwrite: bool,
) -> Result<()> {
    let owner_limit = max_owners.context(
        "refusing to inspect all remaining GitHub owners without --max-owners; pass an explicit limit",
    )?;
    ensure_gh_authenticated(gh_bin)?;

    let owner_candidates = load_remaining_owner_candidates(input_dir)?;
    let total_candidate_package_records = owner_candidates
        .iter()
        .map(|owner| owner.package_count)
        .sum();
    let total_candidate_owners = owner_candidates.len();
    let selected_owners = owner_candidates
        .into_iter()
        .take(owner_limit)
        .collect::<Vec<_>>();
    let selected_package_records = selected_owners
        .iter()
        .map(|owner| owner.package_count)
        .sum();

    let mut inspected_owners = 0usize;
    let mut skipped_owners = 0usize;
    let mut missing_owners = 0usize;
    let mut error_owners = 0usize;
    let mut user_owners = 0usize;
    let mut organization_owners = 0usize;
    let mut unknown_type_owners = 0usize;
    let mut owners_with_public_email = 0usize;
    let mut owners_with_website = 0usize;
    let mut owners_with_company = 0usize;
    let mut owners_with_location = 0usize;
    let mut owners_with_twitter_username = 0usize;
    let mut owners_with_any_contact_surface = 0usize;
    let mut written_records = 0usize;

    for owner in &selected_owners {
        let output_path = github_owner_profile_output_path(output_dir, &owner.requested_owner);
        if output_path.exists() && !overwrite {
            let record = load_existing_owner_profile_record(&output_path)?;
            apply_owner_profile_summary_counts(
                &record.profile,
                &mut inspected_owners,
                &mut missing_owners,
                &mut error_owners,
                &mut user_owners,
                &mut organization_owners,
                &mut unknown_type_owners,
                &mut owners_with_public_email,
                &mut owners_with_website,
                &mut owners_with_company,
                &mut owners_with_location,
                &mut owners_with_twitter_username,
                &mut owners_with_any_contact_surface,
            );
            skipped_owners += 1;
            continue;
        }

        let record = inspect_github_owner_profile(gh_bin, owner)?;
        apply_owner_profile_summary_counts(
            &record.profile,
            &mut inspected_owners,
            &mut missing_owners,
            &mut error_owners,
            &mut user_owners,
            &mut organization_owners,
            &mut unknown_type_owners,
            &mut owners_with_public_email,
            &mut owners_with_website,
            &mut owners_with_company,
            &mut owners_with_location,
            &mut owners_with_twitter_username,
            &mut owners_with_any_contact_surface,
        );

        write_json_atomic(&output_path, &record)?;
        written_records += 1;
    }

    let summary = GithubOwnerProfileInspectionSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        output_dir: output_dir.display().to_string(),
        owner_limit,
        total_candidate_owners,
        total_candidate_package_records,
        selected_owners: selected_owners.len(),
        selected_package_records,
        inspected_owners,
        skipped_owners,
        missing_owners,
        error_owners,
        user_owners,
        organization_owners,
        unknown_type_owners,
        owners_with_public_email,
        owners_with_website,
        owners_with_company,
        owners_with_location,
        owners_with_twitter_username,
        owners_with_any_contact_surface,
        written_records,
        top_selected_owners: selected_owners
            .iter()
            .take(50)
            .map(|owner| TopOwnerSummary {
                requested_owner: owner.requested_owner.clone(),
                package_count: owner.package_count,
                canonical_repo_count: owner.canonical_repo_count,
                source_batch_id: owner.source_batch_id.clone(),
            })
            .collect(),
    };
    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "total_candidate_owners={} total_candidate_package_records={} selected_owners={} selected_package_records={} inspected_owners={} skipped_owners={} missing_owners={} error_owners={} user_owners={} organization_owners={} unknown_type_owners={} owners_with_public_email={} owners_with_website={} owners_with_company={} owners_with_location={} owners_with_twitter_username={} owners_with_any_contact_surface={} written_records={} output_dir={}",
        summary.total_candidate_owners,
        summary.total_candidate_package_records,
        summary.selected_owners,
        summary.selected_package_records,
        summary.inspected_owners,
        summary.skipped_owners,
        summary.missing_owners,
        summary.error_owners,
        summary.user_owners,
        summary.organization_owners,
        summary.unknown_type_owners,
        summary.owners_with_public_email,
        summary.owners_with_website,
        summary.owners_with_company,
        summary.owners_with_location,
        summary.owners_with_twitter_username,
        summary.owners_with_any_contact_surface,
        summary.written_records,
        output_dir.display()
    );
    for owner in summary.top_selected_owners.iter().take(10) {
        println!(
            "selected_owner requested_owner={} package_count={} canonical_repo_count={} source_batch_id={}",
            owner.requested_owner,
            owner.package_count,
            owner.canonical_repo_count,
            owner.source_batch_id
        );
    }

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
struct ResponsiveStewardOwnerInputRecord {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
    sample_package_ids: Vec<String>,
    sample_input_names: Vec<String>,
    batch_id: String,
    analysis: ResponsiveStewardOwnerInputAnalysis,
}

#[derive(Debug, Clone, Deserialize)]
struct ResponsiveStewardOwnerInputAnalysis {
    status: ResponsiveStewardOwnerInputAnalysisStatus,
    inference: Option<ResponsiveStewardOwnerInputInference>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResponsiveStewardOwnerInputAnalysisStatus {
    EvidenceOnly,
    Completed,
    Error,
}

#[derive(Debug, Clone, Deserialize)]
struct ResponsiveStewardOwnerInputInference {
    responsiveness_assessment: ResponsivenessAssessment,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResponsivenessAssessment {
    LikelyResponsive,
    Unclear,
    UnlikelyResponsive,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct RemainingOwnerCandidate {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
    sample_package_ids: Vec<String>,
    sample_input_names: Vec<String>,
    source_batch_id: String,
    source_record_path: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct GithubOwnerProfileRecord {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
    sample_package_ids: Vec<String>,
    sample_input_names: Vec<String>,
    source_batch_id: String,
    source_record_path: String,
    profile: GithubOwnerProfileAnalysis,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct GithubOwnerProfileAnalysis {
    status: GithubOwnerProfileStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_type: Option<GithubOwnerType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    website_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    company: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    twitter_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_repo_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    followers: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    following: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    site_admin: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum GithubOwnerProfileStatus {
    Completed,
    Missing,
    Error,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum GithubOwnerType {
    User,
    Organization,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct GithubOwnerProfileInspectionSummary {
    analyzed_input_dir: String,
    output_dir: String,
    owner_limit: usize,
    total_candidate_owners: usize,
    total_candidate_package_records: usize,
    selected_owners: usize,
    selected_package_records: usize,
    inspected_owners: usize,
    skipped_owners: usize,
    missing_owners: usize,
    error_owners: usize,
    user_owners: usize,
    organization_owners: usize,
    unknown_type_owners: usize,
    owners_with_public_email: usize,
    owners_with_website: usize,
    owners_with_company: usize,
    owners_with_location: usize,
    owners_with_twitter_username: usize,
    owners_with_any_contact_surface: usize,
    written_records: usize,
    top_selected_owners: Vec<TopOwnerSummary>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct TopOwnerSummary {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    source_batch_id: String,
}

#[derive(Debug, Deserialize)]
struct GithubOwnerRestResponse {
    login: String,
    #[serde(rename = "type")]
    owner_type: String,
    html_url: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    company: Option<String>,
    #[serde(default)]
    blog: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    bio: Option<String>,
    #[serde(default)]
    twitter_username: Option<String>,
    #[serde(default)]
    public_repos: Option<u64>,
    #[serde(default)]
    followers: Option<u64>,
    #[serde(default)]
    following: Option<u64>,
    #[serde(default)]
    site_admin: bool,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

fn load_existing_owner_profile_record(output_path: &Path) -> Result<GithubOwnerProfileRecord> {
    let file = File::open(output_path).with_context(|| {
        format!(
            "failed to open existing owner profile {}",
            output_path.display()
        )
    })?;
    serde_json::from_reader(BufReader::new(file)).with_context(|| {
        format!(
            "failed to parse existing owner profile {}",
            output_path.display()
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_owner_profile_summary_counts(
    profile: &GithubOwnerProfileAnalysis,
    inspected_owners: &mut usize,
    missing_owners: &mut usize,
    error_owners: &mut usize,
    user_owners: &mut usize,
    organization_owners: &mut usize,
    unknown_type_owners: &mut usize,
    owners_with_public_email: &mut usize,
    owners_with_website: &mut usize,
    owners_with_company: &mut usize,
    owners_with_location: &mut usize,
    owners_with_twitter_username: &mut usize,
    owners_with_any_contact_surface: &mut usize,
) {
    match profile.status {
        GithubOwnerProfileStatus::Completed => {
            *inspected_owners += 1;
            match profile.owner_type {
                Some(GithubOwnerType::User) => *user_owners += 1,
                Some(GithubOwnerType::Organization) => *organization_owners += 1,
                Some(GithubOwnerType::Unknown) | None => *unknown_type_owners += 1,
            }
            if profile.public_email.is_some() {
                *owners_with_public_email += 1;
            }
            if profile.website_url.is_some() {
                *owners_with_website += 1;
            }
            if profile.company.is_some() {
                *owners_with_company += 1;
            }
            if profile.location.is_some() {
                *owners_with_location += 1;
            }
            if profile.twitter_username.is_some() {
                *owners_with_twitter_username += 1;
            }
            if profile.public_email.is_some()
                || profile.website_url.is_some()
                || profile.company.is_some()
                || profile.location.is_some()
                || profile.twitter_username.is_some()
            {
                *owners_with_any_contact_surface += 1;
            }
        }
        GithubOwnerProfileStatus::Missing => {
            *missing_owners += 1;
        }
        GithubOwnerProfileStatus::Error => {
            *error_owners += 1;
        }
    }
}

fn load_remaining_owner_candidates(input_dir: &Path) -> Result<Vec<RemainingOwnerCandidate>> {
    let owners_dir = input_dir.join("owners");
    let mut candidates = Vec::new();

    for entry in fs::read_dir(&owners_dir)
        .with_context(|| format!("failed to read owner directory {}", owners_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(OsStr::to_str) != Some("json") {
            continue;
        }

        let file = File::open(&path).with_context(|| {
            format!("failed to open responsive-steward owner {}", path.display())
        })?;
        let record: ResponsiveStewardOwnerInputRecord =
            serde_json::from_reader(BufReader::new(file)).with_context(|| {
                format!(
                    "failed to parse responsive-steward owner record {}",
                    path.display()
                )
            })?;
        if record.analysis.status != ResponsiveStewardOwnerInputAnalysisStatus::Completed {
            continue;
        }
        let Some(inference) = record.analysis.inference.as_ref() else {
            continue;
        };
        if inference.responsiveness_assessment == ResponsivenessAssessment::LikelyResponsive {
            continue;
        }

        candidates.push(RemainingOwnerCandidate {
            requested_owner: record.requested_owner,
            package_count: record.package_count,
            canonical_repo_count: record.canonical_repo_count,
            sample_repo_slugs: record.sample_repo_slugs,
            sample_package_ids: record.sample_package_ids,
            sample_input_names: record.sample_input_names,
            source_batch_id: record.batch_id,
            source_record_path: path.display().to_string(),
        });
    }

    candidates.sort_by(|left, right| {
        right
            .package_count
            .cmp(&left.package_count)
            .then_with(|| right.canonical_repo_count.cmp(&left.canonical_repo_count))
            .then_with(|| left.requested_owner.cmp(&right.requested_owner))
    });

    Ok(candidates)
}

fn inspect_github_owner_profile(
    gh_bin: &Path,
    owner: &RemainingOwnerCandidate,
) -> Result<GithubOwnerProfileRecord> {
    let profile = match fetch_github_owner_profile(gh_bin, &owner.requested_owner)? {
        GithubOwnerFetchOutcome::Completed(response) => GithubOwnerProfileAnalysis {
            status: GithubOwnerProfileStatus::Completed,
            owner_type: Some(normalize_owner_type(&response.owner_type)),
            login: Some(response.login),
            display_name: trim_to_option(response.name),
            profile_url: Some(response.html_url),
            public_email: trim_to_option(response.email),
            website_url: trim_to_option(response.blog),
            company: trim_to_option(response.company),
            location: trim_to_option(response.location),
            bio: trim_to_option(response.bio),
            twitter_username: trim_to_option(response.twitter_username),
            public_repo_count: response.public_repos,
            followers: response.followers,
            following: response.following,
            site_admin: Some(response.site_admin),
            created_at: trim_to_option(response.created_at),
            updated_at: trim_to_option(response.updated_at),
            error: None,
        },
        GithubOwnerFetchOutcome::Missing => GithubOwnerProfileAnalysis {
            status: GithubOwnerProfileStatus::Missing,
            owner_type: None,
            login: Some(owner.requested_owner.clone()),
            display_name: None,
            profile_url: None,
            public_email: None,
            website_url: None,
            company: None,
            location: None,
            bio: None,
            twitter_username: None,
            public_repo_count: None,
            followers: None,
            following: None,
            site_admin: None,
            created_at: None,
            updated_at: None,
            error: None,
        },
        GithubOwnerFetchOutcome::Error(error) => GithubOwnerProfileAnalysis {
            status: GithubOwnerProfileStatus::Error,
            owner_type: None,
            login: Some(owner.requested_owner.clone()),
            display_name: None,
            profile_url: None,
            public_email: None,
            website_url: None,
            company: None,
            location: None,
            bio: None,
            twitter_username: None,
            public_repo_count: None,
            followers: None,
            following: None,
            site_admin: None,
            created_at: None,
            updated_at: None,
            error: Some(error),
        },
    };

    Ok(GithubOwnerProfileRecord {
        requested_owner: owner.requested_owner.clone(),
        package_count: owner.package_count,
        canonical_repo_count: owner.canonical_repo_count,
        sample_repo_slugs: owner.sample_repo_slugs.clone(),
        sample_package_ids: owner.sample_package_ids.clone(),
        sample_input_names: owner.sample_input_names.clone(),
        source_batch_id: owner.source_batch_id.clone(),
        source_record_path: owner.source_record_path.clone(),
        profile,
    })
}

enum GithubOwnerFetchOutcome {
    Completed(GithubOwnerRestResponse),
    Missing,
    Error(String),
}

fn fetch_github_owner_profile(
    gh_bin: &Path,
    requested_owner: &str,
) -> Result<GithubOwnerFetchOutcome> {
    let output = Command::new(gh_bin)
        .arg("api")
        .arg("--header")
        .arg("Accept: application/vnd.github+json")
        .arg(format!("users/{requested_owner}"))
        .output()
        .with_context(|| {
            format!(
                "failed to execute {} api users/{}",
                gh_bin.display(),
                requested_owner
            )
        })?;

    if output.status.success() {
        let response: GithubOwnerRestResponse = serde_json::from_slice(&output.stdout)
            .with_context(|| format!("failed to parse gh api users/{} output", requested_owner))?;
        return Ok(GithubOwnerFetchOutcome::Completed(response));
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let details = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    if details.contains("HTTP 404") || details.contains("Not Found") {
        return Ok(GithubOwnerFetchOutcome::Missing);
    }

    Ok(GithubOwnerFetchOutcome::Error(details.to_owned()))
}

fn normalize_owner_type(value: &str) -> GithubOwnerType {
    match value.trim() {
        "User" => GithubOwnerType::User,
        "Organization" => GithubOwnerType::Organization,
        _ => GithubOwnerType::Unknown,
    }
}

fn trim_to_option(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn github_owner_profile_output_path(
    output_dir: &Path,
    requested_owner: &str,
) -> std::path::PathBuf {
    output_dir
        .join("owners")
        .join(format!("{requested_owner}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    #[test]
    fn loads_only_remaining_completed_owner_candidates() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("08-llm-responsive-stewards/owners");
        fs::create_dir_all(&input_dir).unwrap();

        fs::write(
            input_dir.join("libyal.json"),
            r#"
{
  "requested_owner": "libyal",
  "package_count": 117,
  "canonical_repo_count": 31,
  "sample_repo_slugs": ["libyal/libewf"],
  "sample_package_ids": ["libewf@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0001",
    "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "unclear"
    }
  }
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("fcitx.json"),
            r#"
{
  "requested_owner": "fcitx",
  "package_count": 173,
  "canonical_repo_count": 43,
  "sample_repo_slugs": ["fcitx/fcitx5"],
  "sample_package_ids": ["fcitx@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0001",
    "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "likely_responsive"
    }
  }
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("errored.json"),
            r#"
{
  "requested_owner": "errored",
  "package_count": 10,
  "canonical_repo_count": 1,
  "sample_repo_slugs": ["errored/project"],
  "sample_package_ids": ["errored@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0001",
  "analysis": {
    "status": "error",
    "inference": null
  }
}
"#,
        )
        .unwrap();

        let candidates =
            load_remaining_owner_candidates(&temp_dir.path().join("08-llm-responsive-stewards"))
                .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].requested_owner, "libyal");
        assert_eq!(candidates[0].package_count, 117);
        assert_eq!(candidates[0].source_batch_id, "batch-0001");
    }

    #[test]
    fn inspects_remaining_owners_with_fake_gh() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("08-llm-responsive-stewards/owners");
        let output_dir = temp_dir.path().join("09-github-owner-profiles");
        fs::create_dir_all(&input_dir).unwrap();

        fs::write(
            input_dir.join("libyal.json"),
            r#"
{
  "requested_owner": "libyal",
  "package_count": 117,
  "canonical_repo_count": 31,
  "sample_repo_slugs": ["libyal/libewf"],
  "sample_package_ids": ["libewf@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0001",
    "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "unclear"
    }
  }
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("stackforge.json"),
            r#"
{
  "requested_owner": "stackforge",
  "package_count": 22,
  "canonical_repo_count": 5,
  "sample_repo_slugs": ["stackforge/project"],
  "sample_package_ids": ["stackforge@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0002",
    "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "unlikely_responsive"
    }
  }
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("missingowner.json"),
            r#"
{
  "requested_owner": "missingowner",
  "package_count": 11,
  "canonical_repo_count": 2,
  "sample_repo_slugs": ["missingowner/project"],
  "sample_package_ids": ["missingowner@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0003",
    "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "unclear"
    }
  }
}
"#,
        )
        .unwrap();

        let gh_path = temp_dir.path().join("fake-gh.sh");
        fs::write(
            &gh_path,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "gh version 2.0.0"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  exit 0
fi
if [ "$1" = "api" ]; then
  case "$4" in
    users/libyal)
      cat <<'EOF'
{"login":"libyal","type":"User","html_url":"https://github.com/libyal","name":"Joachim Metz","company":"","blog":"https://libyal.github.io","email":null,"location":"NL","bio":"forensics","twitter_username":null,"public_repos":31,"followers":100,"following":0,"site_admin":false,"created_at":"2011-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}
EOF
      exit 0
      ;;
    users/stackforge)
      cat <<'EOF'
{"login":"stackforge","type":"Organization","html_url":"https://github.com/stackforge","name":"StackForge","company":"OpenInfra Foundation","blog":"","email":"contact@example.org","location":"","bio":"OpenStack infra","twitter_username":"stackforge","public_repos":5,"followers":50,"following":0,"site_admin":false,"created_at":"2012-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}
EOF
      exit 0
      ;;
    users/missingowner)
      echo "gh: Not Found (HTTP 404)" >&2
      exit 1
      ;;
  esac
fi
echo "unexpected args: $*" >&2
exit 1
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&gh_path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&gh_path, permissions).unwrap();

        run(
            &temp_dir.path().join("08-llm-responsive-stewards"),
            &output_dir,
            &gh_path,
            Some(3),
            true,
        )
        .unwrap();

        let file = File::open(output_dir.join("summary.json")).unwrap();
        let summary: GithubOwnerProfileInspectionSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.total_candidate_owners, 3);
        assert_eq!(summary.selected_owners, 3);
        assert_eq!(summary.inspected_owners, 2);
        assert_eq!(summary.missing_owners, 1);
        assert_eq!(summary.user_owners, 1);
        assert_eq!(summary.organization_owners, 1);
        assert_eq!(summary.owners_with_public_email, 1);
        assert_eq!(summary.owners_with_website, 1);
        assert_eq!(summary.owners_with_company, 1);
        assert_eq!(summary.owners_with_location, 1);
        assert_eq!(summary.owners_with_twitter_username, 1);
        assert_eq!(summary.owners_with_any_contact_surface, 2);
        assert_eq!(summary.written_records, 3);

        let file = File::open(output_dir.join("owners/stackforge.json")).unwrap();
        let record: GithubOwnerProfileRecord =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(record.profile.status, GithubOwnerProfileStatus::Completed);
        assert_eq!(
            record.profile.owner_type,
            Some(GithubOwnerType::Organization)
        );
        assert_eq!(
            record.profile.public_email,
            Some("contact@example.org".to_owned())
        );
        assert_eq!(
            record.profile.twitter_username,
            Some("stackforge".to_owned())
        );
    }

    #[test]
    fn reuses_existing_owner_profiles_in_summary_counts() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("08-llm-responsive-stewards/owners");
        let output_dir = temp_dir.path().join("09-github-owner-profiles");
        fs::create_dir_all(&input_dir).unwrap();
        fs::create_dir_all(output_dir.join("owners")).unwrap();

        fs::write(
            input_dir.join("libyal.json"),
            r#"
{
  "requested_owner": "libyal",
  "package_count": 117,
  "canonical_repo_count": 31,
  "sample_repo_slugs": ["libyal/libewf"],
  "sample_package_ids": ["libewf@1"],
  "sample_input_names": ["debian-bookworm"],
  "batch_id": "batch-0001",
  "analysis": {
    "status": "completed",
    "inference": {
      "responsiveness_assessment": "unclear"
    }
  }
}
"#,
        )
        .unwrap();

        fs::write(
            output_dir.join("owners/libyal.json"),
            r#"
{
  "requested_owner": "libyal",
  "package_count": 117,
  "canonical_repo_count": 31,
  "sample_repo_slugs": ["libyal/libewf"],
  "sample_package_ids": ["libewf@1"],
  "sample_input_names": ["debian-bookworm"],
  "source_batch_id": "batch-0001",
  "source_record_path": "pipeline/steps/08-llm-responsive-stewards/owners/libyal.json",
  "profile": {
    "status": "completed",
    "owner_type": "user",
    "login": "libyal",
    "display_name": "Joachim Metz",
    "profile_url": "https://github.com/libyal",
    "public_email": null,
    "website_url": "https://libyal.github.io",
    "company": null,
    "location": "NL",
    "bio": "forensics",
    "twitter_username": null,
    "public_repo_count": 31,
    "followers": 100,
    "following": 0,
    "site_admin": false,
    "created_at": "2011-01-01T00:00:00Z",
    "updated_at": "2026-01-01T00:00:00Z"
  }
}
"#,
        )
        .unwrap();

        let gh_path = temp_dir.path().join("fake-gh.sh");
        fs::write(
            &gh_path,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "gh version 2.0.0"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  exit 0
fi
echo "gh should not be called for skipped records" >&2
exit 99
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&gh_path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&gh_path, permissions).unwrap();

        run(
            &temp_dir.path().join("08-llm-responsive-stewards"),
            &output_dir,
            &gh_path,
            Some(1),
            false,
        )
        .unwrap();

        let file = File::open(output_dir.join("summary.json")).unwrap();
        let summary: GithubOwnerProfileInspectionSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.selected_owners, 1);
        assert_eq!(summary.skipped_owners, 1);
        assert_eq!(summary.inspected_owners, 1);
        assert_eq!(summary.user_owners, 1);
        assert_eq!(summary.organization_owners, 0);
        assert_eq!(summary.owners_with_website, 1);
        assert_eq!(summary.owners_with_location, 1);
        assert_eq!(summary.owners_with_any_contact_surface, 1);
        assert_eq!(summary.written_records, 0);
    }
}
