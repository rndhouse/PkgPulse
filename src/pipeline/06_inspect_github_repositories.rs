use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::pipeline::common::{ensure_gh_authenticated, ensure_tools_available, write_json_atomic};
use crate::pipeline::schema::GithubUrlKind;

const GITHUB_RECENT_COMMIT_WINDOW_DAYS: u64 = 90;
const GITHUB_RECENT_PULL_REQUEST_WINDOW_DAYS: u64 = 180;
const GITHUB_RECENT_RELEASE_WINDOW_DAYS: u64 = 365;
const GITHUB_OPEN_PULL_REQUEST_SAMPLE_SIZE: usize = 20;
const GITHUB_OPEN_ISSUE_SAMPLE_SIZE: usize = 20;
const GITHUB_ISSUE_COMMENT_SAMPLE_SIZE: usize = 20;
const GITHUB_REPOSITORY_INSPECTION_QUERY: &str = r#"
query($owner: String!, $name: String!, $sinceCommits: GitTimestamp!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    url
    homepageUrl
    securityPolicyUrl
    isArchived
    isFork
    isPrivate
    createdAt
    updatedAt
    pushedAt
    stargazerCount
    forkCount
    defaultBranchRef {
      name
      target {
        ... on Commit {
          history(first: 100, since: $sinceCommits) {
            totalCount
            nodes {
              author {
                user {
                  login
                }
              }
            }
          }
        }
      }
    }
    mergedPullRequests: pullRequests(first: 100, states: MERGED, orderBy: { field: UPDATED_AT, direction: DESC }) {
      nodes {
        createdAt
        mergedAt
        author {
          login
        }
        mergedBy {
          login
        }
      }
    }
    openPullRequests: pullRequests(first: 20, states: OPEN, orderBy: { field: CREATED_AT, direction: ASC }) {
      totalCount
      nodes {
        createdAt
        author {
          login
        }
      }
    }
    openIssues: issues(first: 20, states: OPEN, orderBy: { field: CREATED_AT, direction: ASC }) {
      totalCount
      nodes {
        createdAt
        author {
          login
        }
        comments(first: 20) {
          totalCount
          nodes {
            createdAt
            author {
              login
            }
          }
        }
      }
    }
    releases(first: 20, orderBy: { field: CREATED_AT, direction: DESC }) {
      nodes {
        createdAt
        isDraft
        author {
          login
        }
      }
    }
    rootCodeowners: object(expression: "HEAD:CODEOWNERS") {
      ... on Blob {
        text
      }
    }
    githubCodeowners: object(expression: "HEAD:.github/CODEOWNERS") {
      ... on Blob {
        text
      }
    }
    docsCodeowners: object(expression: "HEAD:docs/CODEOWNERS") {
      ... on Blob {
        text
      }
    }
    rootMaintainers: object(expression: "HEAD:MAINTAINERS") {
      ... on Blob {
        text
      }
    }
    githubMaintainers: object(expression: "HEAD:.github/MAINTAINERS") {
      ... on Blob {
        text
      }
    }
    rootSecurity: object(expression: "HEAD:SECURITY.md") {
      ... on Blob {
        text
      }
    }
    githubSecurity: object(expression: "HEAD:.github/SECURITY.md") {
      ... on Blob {
        text
      }
    }
  }
}
"#;

/// Inspect canonical GitHub repositories with the GitHub CLI.
pub(crate) fn run(
    input_dir: &Path,
    output_dir: &Path,
    gh_bin: &Path,
    max_repos: Option<usize>,
    overwrite: bool,
) -> Result<()> {
    let repo_limit = max_repos.context(
        "refusing to inspect all GitHub repositories without --max-repos; pass an explicit limit",
    )?;
    ensure_tools_available(&["date"])?;
    ensure_gh_authenticated(gh_bin)?;

    let cutoffs = github_activity_cutoffs()?;
    let repo_inputs = load_github_repo_inputs(input_dir)?;
    let total_candidate_package_records =
        repo_inputs.iter().map(|repo| repo.package_refs.len()).sum();
    let total_candidate_repositories = repo_inputs.len();
    let selected_repositories = repo_inputs.into_iter().take(repo_limit).collect::<Vec<_>>();
    let selected_package_records = selected_repositories
        .iter()
        .map(|repo| repo.package_refs.len())
        .sum();

    let mut inspected_repositories = 0usize;
    let mut skipped_repositories = 0usize;
    let mut repos_with_explicit_maintainers = 0usize;
    let mut repos_with_recent_merge_actors = 0usize;
    let mut repos_with_recent_release_authors = 0usize;
    let mut repos_with_recent_commit_authors = 0usize;
    let mut repos_with_security_policy = 0usize;
    let mut repos_with_open_pull_requests = 0usize;
    let mut repos_with_open_issues = 0usize;
    let mut repos_with_non_author_issue_responses = 0usize;
    let mut repos_with_maintainer_issue_responses = 0usize;
    let mut repos_with_single_active_maintainer_risk = 0usize;
    let mut maintenance_status_counts = BTreeMap::<GithubMaintenanceStatus, usize>::new();

    for repo_input in selected_repositories {
        let output_path =
            github_repository_output_path(output_dir, &repo_input.requested_repo_slug);
        if output_path.exists() && !overwrite {
            skipped_repositories += 1;
            continue;
        }

        let record = inspect_github_repository(gh_bin, &repo_input, &cutoffs)?;
        if !record
            .maintainer_signals
            .explicit_maintainer_handles
            .is_empty()
        {
            repos_with_explicit_maintainers += 1;
        }
        if !record.recent_activity.recent_merge_logins_180d.is_empty() {
            repos_with_recent_merge_actors += 1;
        }
        if !record
            .recent_activity
            .recent_release_author_logins_365d
            .is_empty()
        {
            repos_with_recent_release_authors += 1;
        }
        if !record
            .recent_activity
            .recent_commit_author_logins_90d
            .is_empty()
        {
            repos_with_recent_commit_authors += 1;
        }
        if record.security_signals.security_policy_url.is_some()
            || !record.security_signals.security_policy_files.is_empty()
        {
            repos_with_security_policy += 1;
        }
        if record.responsiveness_signals.open_pull_request_count > 0 {
            repos_with_open_pull_requests += 1;
        }
        if record.responsiveness_signals.open_issue_count > 0 {
            repos_with_open_issues += 1;
        }
        if record
            .responsiveness_signals
            .issues_with_non_author_response_sampled
            > 0
        {
            repos_with_non_author_issue_responses += 1;
        }
        if record
            .responsiveness_signals
            .issues_with_maintainer_response_sampled
            > 0
        {
            repos_with_maintainer_issue_responses += 1;
        }
        if record
            .maintainer_concentration_signals
            .single_active_maintainer_risk
        {
            repos_with_single_active_maintainer_risk += 1;
        }
        *maintenance_status_counts
            .entry(record.maintenance_assessment.status)
            .or_insert(0) += 1;

        write_github_repository_inspection_record(output_dir, &record, overwrite)?;
        inspected_repositories += 1;
    }

    let summary = GithubRepositoryInspectionSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        output_dir: output_dir.display().to_string(),
        repo_limit,
        commit_window_start: cutoffs.commit_window_start.clone(),
        pull_request_window_start: cutoffs.pull_request_window_start.clone(),
        release_window_start: cutoffs.release_window_start.clone(),
        open_pull_request_sample_size: GITHUB_OPEN_PULL_REQUEST_SAMPLE_SIZE,
        open_issue_sample_size: GITHUB_OPEN_ISSUE_SAMPLE_SIZE,
        issue_comment_sample_size: GITHUB_ISSUE_COMMENT_SAMPLE_SIZE,
        total_candidate_package_records,
        total_candidate_repositories,
        selected_package_records,
        selected_repositories: repo_limit.min(total_candidate_repositories),
        inspected_repositories,
        skipped_repositories,
        repos_with_explicit_maintainers,
        repos_with_recent_merge_actors,
        repos_with_recent_release_authors,
        repos_with_recent_commit_authors,
        repos_with_security_policy,
        repos_with_open_pull_requests,
        repos_with_open_issues,
        repos_with_non_author_issue_responses,
        repos_with_maintainer_issue_responses,
        repos_with_single_active_maintainer_risk,
        maintenance_status_counts: sorted_github_maintenance_status_counts(
            &maintenance_status_counts,
        ),
    };

    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "repo_limit={} total_candidate_repositories={} selected_repositories={} inspected_repositories={} skipped_repositories={} output_dir={}",
        summary.repo_limit,
        summary.total_candidate_repositories,
        summary.selected_repositories,
        summary.inspected_repositories,
        summary.skipped_repositories,
        output_dir.display()
    );

    for item in summary.maintenance_status_counts.iter().take(10) {
        println!(
            "maintenance_status status={} repo_count={}",
            item.status.as_str(),
            item.repo_count
        );
    }

    Ok(())
}

fn github_activity_cutoffs() -> Result<GithubActivityCutoffs> {
    Ok(GithubActivityCutoffs {
        commit_window_start: format_utc_timestamp_days_ago(GITHUB_RECENT_COMMIT_WINDOW_DAYS)?,
        pull_request_window_start: format_utc_timestamp_days_ago(
            GITHUB_RECENT_PULL_REQUEST_WINDOW_DAYS,
        )?,
        release_window_start: format_utc_timestamp_days_ago(GITHUB_RECENT_RELEASE_WINDOW_DAYS)?,
    })
}

fn format_utc_timestamp_days_ago(days: u64) -> Result<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is set before the Unix epoch")?;
    let target_seconds = now
        .as_secs()
        .saturating_sub(days.saturating_mul(24 * 60 * 60));
    let output = Command::new("date")
        .arg("-u")
        .arg("-d")
        .arg(format!("@{target_seconds}"))
        .arg("+%Y-%m-%dT%H:%M:%SZ")
        .output()
        .context("failed to execute date for UTC cutoff formatting")?;

    if !output.status.success() {
        bail!("date failed while formatting UTC cutoff {}", output.status);
    }

    let timestamp =
        String::from_utf8(output.stdout).context("date emitted invalid UTF-8 output")?;
    Ok(timestamp.trim().to_owned())
}

fn load_github_repo_inputs(input_dir: &Path) -> Result<Vec<GithubRepoInput>> {
    let mut grouped = BTreeMap::<String, GithubRepoInput>::new();

    for entry in fs::read_dir(input_dir)
        .with_context(|| format!("failed to read input directory {}", input_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        for package_entry in fs::read_dir(&path)
            .with_context(|| format!("failed to read package directory {}", path.display()))?
        {
            let package_entry = package_entry?;
            let package_path = package_entry.path();
            if package_path.extension().and_then(OsStr::to_str) != Some("json") {
                continue;
            }

            let file = File::open(&package_path).with_context(|| {
                format!(
                    "failed to open normalized GitHub record {}",
                    package_path.display()
                )
            })?;
            let record: GithubRepositoryInspectionInputCandidate =
                serde_json::from_reader(BufReader::new(file)).with_context(|| {
                    format!(
                        "failed to parse GitHub inspection candidate record {}",
                        package_path.display()
                    )
                })?;
            if record.analysis_lane == GithubInspectionInputLane::FastPathSkip {
                continue;
            }

            let Some(canonical_repo_slug) = record.canonical_repo_slug.as_deref() else {
                continue;
            };
            let key = canonical_repo_slug.to_ascii_lowercase();
            let repo = grouped
                .entry(key.clone())
                .or_insert_with(|| GithubRepoInput {
                    requested_repo_slug: key.clone(),
                    requested_repo_url: format!("https://github.com/{key}"),
                    package_refs: Vec::new(),
                });
            repo.package_refs.push(GithubRepoPackageRef {
                input_name: record.input_name,
                package_id: record.package_id,
                homepage: record.homepage,
                normalized_github_url: record.normalized_github_url,
                url_kind: record.url_kind,
                stale: record.stale,
            });
        }
    }

    let mut repos = grouped.into_values().collect::<Vec<_>>();
    for repo in &mut repos {
        repo.package_refs.sort_by(|left, right| {
            left.input_name
                .cmp(&right.input_name)
                .then_with(|| left.package_id.cmp(&right.package_id))
        });
    }
    repos.sort_by(|left, right| left.requested_repo_slug.cmp(&right.requested_repo_slug));

    Ok(repos)
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum GithubInspectionInputLane {
    FastPathSkip,
    NeedsGithubResolution,
}

impl Default for GithubInspectionInputLane {
    fn default() -> Self {
        Self::NeedsGithubResolution
    }
}

#[derive(Debug, Deserialize)]
struct GithubRepositoryInspectionInputCandidate {
    package_id: String,
    input_name: String,
    homepage: String,
    normalized_github_url: String,
    #[serde(default)]
    canonical_repo_slug: Option<String>,
    url_kind: GithubUrlKind,
    #[serde(default)]
    stale: Option<bool>,
    #[serde(default)]
    analysis_lane: GithubInspectionInputLane,
}

fn inspect_github_repository(
    gh_bin: &Path,
    repo_input: &GithubRepoInput,
    cutoffs: &GithubActivityCutoffs,
) -> Result<GithubRepositoryInspectionRecord> {
    let response =
        fetch_github_repository_graphql(gh_bin, &repo_input.requested_repo_slug, cutoffs)
            .with_context(|| {
                format!(
                    "failed to inspect GitHub repository {}",
                    repo_input.requested_repo_slug
                )
            })?;

    if let Some(repository) = response.data.repository {
        let repo_metadata = GithubRepositoryMetadata {
            resolved_repo_slug: repository.name_with_owner.clone(),
            resolved_repo_url: repository.url.clone(),
            homepage_url: repository.homepage_url.clone(),
            is_archived: repository.is_archived,
            is_fork: repository.is_fork,
            is_private: repository.is_private,
            created_at: repository.created_at.clone(),
            updated_at: repository.updated_at.clone(),
            pushed_at: repository.pushed_at.clone(),
            default_branch: repository
                .default_branch_ref
                .as_ref()
                .map(|branch| branch.name.clone()),
            stargazer_count: repository.stargazer_count,
            fork_count: repository.fork_count,
        };
        let recent_activity = github_recent_activity(&repository, cutoffs);
        let maintainer_signals = github_maintainer_signals(&repository, &recent_activity);
        let responsiveness_signals =
            github_responsiveness_signals(&repository, &maintainer_signals, cutoffs);
        let security_signals = github_security_signals(&repository);
        let maintenance_assessment =
            infer_github_maintenance_assessment(&repo_metadata, &recent_activity, cutoffs);
        let maintainer_concentration_signals = github_maintainer_concentration_signals(
            &maintainer_signals,
            &recent_activity,
            repo_metadata.is_archived,
        );

        return Ok(GithubRepositoryInspectionRecord {
            requested_repo_slug: repo_input.requested_repo_slug.clone(),
            requested_repo_url: repo_input.requested_repo_url.clone(),
            package_count: repo_input.package_refs.len(),
            package_refs: repo_input.package_refs.clone(),
            maintenance_assessment,
            repo_metadata: Some(repo_metadata),
            recent_activity,
            responsiveness_signals,
            maintainer_signals,
            maintainer_concentration_signals,
            security_signals,
            api_error: None,
        });
    }

    let error_messages = response
        .errors
        .iter()
        .map(|error| error.message.as_str())
        .collect::<Vec<_>>();
    let api_error = if error_messages.is_empty() {
        "repository lookup returned no repository data".to_owned()
    } else {
        error_messages.join("; ")
    };

    Ok(GithubRepositoryInspectionRecord {
        requested_repo_slug: repo_input.requested_repo_slug.clone(),
        requested_repo_url: repo_input.requested_repo_url.clone(),
        package_count: repo_input.package_refs.len(),
        package_refs: repo_input.package_refs.clone(),
        maintenance_assessment: GithubMaintenanceAssessment {
            status: GithubMaintenanceStatus::Missing,
            reasons: vec!["repository_not_found".to_owned()],
        },
        repo_metadata: None,
        recent_activity: GithubRepositoryRecentActivity {
            recent_default_branch_commit_count_90d: 0,
            recent_commit_author_logins_90d: Vec::new(),
            recent_merged_pull_request_count_180d: 0,
            recent_merge_logins_180d: Vec::new(),
            recent_pull_request_author_logins_180d: Vec::new(),
            recent_release_count_365d: 0,
            recent_release_author_logins_365d: Vec::new(),
            latest_merged_pull_request_at: None,
            latest_release_at: None,
        },
        responsiveness_signals: GithubRepositoryResponsivenessSignals {
            open_pull_request_count: 0,
            oldest_open_pull_request_created_at: None,
            open_issue_count: 0,
            oldest_open_issue_created_at: None,
            sampled_merged_pull_requests_180d: 0,
            median_time_to_merge_hours_180d: None,
            sampled_open_issues: 0,
            issues_with_non_author_response_sampled: 0,
            median_time_to_first_non_author_response_hours_open_issues_sampled: None,
            issues_with_maintainer_response_sampled: 0,
            median_time_to_first_maintainer_response_hours_open_issues_sampled: None,
        },
        maintainer_signals: GithubRepositoryMaintainerSignals {
            explicit_maintainer_handles: Vec::new(),
            explicit_maintainer_files: Vec::new(),
            maintainer_candidates: Vec::new(),
        },
        maintainer_concentration_signals: GithubRepositoryMaintainerConcentrationSignals {
            authority_actor_count: 0,
            authority_actors: Vec::new(),
            activity_actor_count: 0,
            activity_actors: Vec::new(),
            effective_maintainer_actor_count: 0,
            effective_maintainer_actors: Vec::new(),
            actor_roles: Vec::new(),
            single_active_maintainer_risk: false,
            single_active_maintainer: None,
            risk_basis: None,
        },
        security_signals: GithubRepositorySecuritySignals {
            security_policy_url: None,
            security_policy_files: Vec::new(),
            security_contact_handles: Vec::new(),
            security_contact_emails: Vec::new(),
        },
        api_error: Some(api_error),
    })
}

fn fetch_github_repository_graphql(
    gh_bin: &Path,
    repo_slug: &str,
    cutoffs: &GithubActivityCutoffs,
) -> Result<GithubGraphqlEnvelope> {
    let (owner, repo) = repo_slug
        .split_once('/')
        .context("expected GitHub repo slug in owner/repo form")?;
    let output = Command::new(gh_bin)
        .arg("api")
        .arg("graphql")
        .arg("-f")
        .arg(format!("query={GITHUB_REPOSITORY_INSPECTION_QUERY}"))
        .arg("-F")
        .arg(format!("owner={owner}"))
        .arg("-F")
        .arg(format!("name={repo}"))
        .arg("-F")
        .arg(format!("sinceCommits={}", cutoffs.commit_window_start))
        .output()
        .with_context(|| format!("failed to execute {} api graphql", gh_bin.display()))?;

    if output.status.success() {
        let stdout =
            String::from_utf8(output.stdout).context("gh api graphql emitted invalid UTF-8")?;
        return serde_json::from_str(&stdout)
            .with_context(|| format!("failed to parse gh GraphQL response for {repo_slug}"));
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let details = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    if is_missing_github_repository_error(details) {
        return Ok(GithubGraphqlEnvelope {
            data: GithubGraphqlData { repository: None },
            errors: vec![GithubGraphqlError {
                message: details.to_owned(),
            }],
        });
    }

    bail!("gh api graphql failed for {repo_slug}: {details}")
}

fn is_missing_github_repository_error(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    normalized.contains("could not resolve to a repository")
        || normalized.contains("not found")
        || normalized.contains("http 404")
}

fn github_recent_activity(
    repository: &GithubGraphqlRepository,
    cutoffs: &GithubActivityCutoffs,
) -> GithubRepositoryRecentActivity {
    let commit_history = repository
        .default_branch_ref
        .as_ref()
        .and_then(|branch| branch.target.as_ref())
        .map(|target| &target.history);

    let recent_commit_author_logins_90d = commit_history
        .map(|history| {
            sorted_unique_strings(history.nodes.iter().filter_map(|commit| {
                commit
                    .author
                    .as_ref()
                    .and_then(|author| author.user.as_ref())
                    .map(|user| user.login.clone())
            }))
        })
        .unwrap_or_default();
    let recent_default_branch_commit_count_90d = commit_history
        .map(|history| history.total_count)
        .unwrap_or(0);

    let recent_pull_requests = repository
        .merged_pull_requests
        .nodes
        .iter()
        .filter(|pull_request| {
            pull_request
                .merged_at
                .as_deref()
                .is_some_and(|merged_at| merged_at >= cutoffs.pull_request_window_start.as_str())
        })
        .collect::<Vec<_>>();
    let recent_merge_logins_180d =
        sorted_unique_strings(recent_pull_requests.iter().filter_map(|pull_request| {
            pull_request
                .merged_by
                .as_ref()
                .map(|actor| actor.login.clone())
        }));
    let recent_pull_request_author_logins_180d =
        sorted_unique_strings(recent_pull_requests.iter().filter_map(|pull_request| {
            pull_request
                .author
                .as_ref()
                .map(|actor| actor.login.clone())
        }));
    let latest_merged_pull_request_at = repository
        .merged_pull_requests
        .nodes
        .iter()
        .filter_map(|pull_request| pull_request.merged_at.as_ref())
        .max()
        .cloned();

    let recent_releases = repository
        .releases
        .nodes
        .iter()
        .filter(|release| !release.is_draft && release.created_at >= cutoffs.release_window_start)
        .collect::<Vec<_>>();
    let recent_release_author_logins_365d = sorted_unique_strings(
        recent_releases
            .iter()
            .filter_map(|release| release.author.as_ref().map(|actor| actor.login.clone())),
    );
    let latest_release_at = repository
        .releases
        .nodes
        .iter()
        .filter(|release| !release.is_draft)
        .map(|release| release.created_at.as_str())
        .max()
        .map(ToOwned::to_owned);

    GithubRepositoryRecentActivity {
        recent_default_branch_commit_count_90d,
        recent_commit_author_logins_90d,
        recent_merged_pull_request_count_180d: recent_pull_requests.len(),
        recent_merge_logins_180d,
        recent_pull_request_author_logins_180d,
        recent_release_count_365d: recent_releases.len(),
        recent_release_author_logins_365d,
        latest_merged_pull_request_at,
        latest_release_at,
    }
}

fn github_responsiveness_signals(
    repository: &GithubGraphqlRepository,
    maintainer_signals: &GithubRepositoryMaintainerSignals,
    cutoffs: &GithubActivityCutoffs,
) -> GithubRepositoryResponsivenessSignals {
    let merged_pull_request_durations_hours_180d = repository
        .merged_pull_requests
        .nodes
        .iter()
        .filter(|pull_request| {
            pull_request
                .merged_at
                .as_deref()
                .is_some_and(|merged_at| merged_at >= cutoffs.pull_request_window_start.as_str())
        })
        .filter_map(|pull_request| {
            let merged_at = pull_request.merged_at.as_deref()?;
            duration_hours_between(&pull_request.created_at, merged_at)
        })
        .collect::<Vec<_>>();

    let maintainer_logins = normalized_github_logins(&maintainer_signals.maintainer_candidates);
    let non_author_issue_response_hours = repository
        .open_issues
        .nodes
        .iter()
        .filter_map(first_non_author_issue_response_hours)
        .collect::<Vec<_>>();
    let maintainer_issue_response_hours = repository
        .open_issues
        .nodes
        .iter()
        .filter_map(|issue| first_maintainer_issue_response_hours(issue, &maintainer_logins))
        .collect::<Vec<_>>();

    GithubRepositoryResponsivenessSignals {
        open_pull_request_count: repository.open_pull_requests.total_count,
        oldest_open_pull_request_created_at: repository
            .open_pull_requests
            .nodes
            .first()
            .map(|pull_request| pull_request.created_at.clone()),
        open_issue_count: repository.open_issues.total_count,
        oldest_open_issue_created_at: repository
            .open_issues
            .nodes
            .first()
            .map(|issue| issue.created_at.clone()),
        sampled_merged_pull_requests_180d: merged_pull_request_durations_hours_180d.len(),
        median_time_to_merge_hours_180d: median_u64(merged_pull_request_durations_hours_180d),
        sampled_open_issues: repository.open_issues.nodes.len(),
        issues_with_non_author_response_sampled: non_author_issue_response_hours.len(),
        median_time_to_first_non_author_response_hours_open_issues_sampled: median_u64(
            non_author_issue_response_hours,
        ),
        issues_with_maintainer_response_sampled: maintainer_issue_response_hours.len(),
        median_time_to_first_maintainer_response_hours_open_issues_sampled: median_u64(
            maintainer_issue_response_hours,
        ),
    }
}

fn github_security_signals(
    repository: &GithubGraphqlRepository,
) -> GithubRepositorySecuritySignals {
    let mut security_policy_files = Vec::new();
    let mut security_contact_handles = BTreeSet::new();
    let mut security_contact_emails = BTreeSet::new();

    for (path, blob) in [
        ("SECURITY.md", repository.root_security.as_ref()),
        (".github/SECURITY.md", repository.github_security.as_ref()),
    ] {
        let Some(blob) = blob else {
            continue;
        };
        security_policy_files.push(path.to_owned());
        security_contact_handles.extend(extract_github_handles(&blob.text));
        security_contact_emails.extend(extract_email_addresses(&blob.text));
    }

    GithubRepositorySecuritySignals {
        security_policy_url: repository.security_policy_url.clone(),
        security_policy_files,
        security_contact_handles: security_contact_handles.into_iter().collect(),
        security_contact_emails: security_contact_emails.into_iter().collect(),
    }
}

fn github_maintainer_signals(
    repository: &GithubGraphqlRepository,
    recent_activity: &GithubRepositoryRecentActivity,
) -> GithubRepositoryMaintainerSignals {
    let mut explicit_maintainer_handles = BTreeSet::new();
    let mut explicit_maintainer_files = Vec::new();

    for (path, blob) in [
        ("CODEOWNERS", repository.root_codeowners.as_ref()),
        (".github/CODEOWNERS", repository.github_codeowners.as_ref()),
        ("docs/CODEOWNERS", repository.docs_codeowners.as_ref()),
        ("MAINTAINERS", repository.root_maintainers.as_ref()),
        (
            ".github/MAINTAINERS",
            repository.github_maintainers.as_ref(),
        ),
    ] {
        let Some(blob) = blob else {
            continue;
        };
        let handles = extract_github_handles(&blob.text);
        if handles.is_empty() {
            continue;
        }
        explicit_maintainer_files.push(path.to_owned());
        explicit_maintainer_handles.extend(handles);
    }

    let mut maintainer_candidates = explicit_maintainer_handles.clone();
    maintainer_candidates.extend(recent_activity.recent_merge_logins_180d.iter().cloned());
    maintainer_candidates.extend(
        recent_activity
            .recent_release_author_logins_365d
            .iter()
            .cloned(),
    );
    if maintainer_candidates.is_empty() {
        maintainer_candidates.extend(
            recent_activity
                .recent_commit_author_logins_90d
                .iter()
                .cloned(),
        );
    }

    GithubRepositoryMaintainerSignals {
        explicit_maintainer_handles: explicit_maintainer_handles.into_iter().collect(),
        explicit_maintainer_files,
        maintainer_candidates: maintainer_candidates.into_iter().collect(),
    }
}

fn github_maintainer_concentration_signals(
    maintainer_signals: &GithubRepositoryMaintainerSignals,
    recent_activity: &GithubRepositoryRecentActivity,
    is_archived: bool,
) -> GithubRepositoryMaintainerConcentrationSignals {
    let mut actor_roles = BTreeMap::<String, BTreeSet<String>>::new();

    add_actor_roles(
        &mut actor_roles,
        &maintainer_signals.explicit_maintainer_handles,
        "explicit_maintainer",
    );
    add_actor_roles(
        &mut actor_roles,
        &recent_activity.recent_merge_logins_180d,
        "recent_merger",
    );
    add_actor_roles(
        &mut actor_roles,
        &recent_activity.recent_release_author_logins_365d,
        "recent_releaser",
    );
    add_actor_roles(
        &mut actor_roles,
        &recent_activity.recent_commit_author_logins_90d,
        "recent_committer",
    );

    let authority_actors = actor_roles
        .iter()
        .filter_map(|(actor, roles)| {
            if roles.contains("explicit_maintainer")
                || roles.contains("recent_merger")
                || roles.contains("recent_releaser")
            {
                Some(actor.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let activity_actors = actor_roles
        .iter()
        .filter_map(|(actor, roles)| {
            if roles.contains("recent_committer")
                || roles.contains("recent_merger")
                || roles.contains("recent_releaser")
            {
                Some(actor.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let (effective_maintainer_actors, risk_basis) = if !authority_actors.is_empty() {
        (
            authority_actors.clone(),
            Some("authority_actors".to_owned()),
        )
    } else if !activity_actors.is_empty() {
        (
            activity_actors.clone(),
            Some("recent_activity_fallback".to_owned()),
        )
    } else {
        (Vec::new(), None)
    };

    let single_active_maintainer = if effective_maintainer_actors.len() == 1 {
        effective_maintainer_actors.first().cloned()
    } else {
        None
    };
    let single_active_maintainer_risk = !is_archived
        && single_active_maintainer
            .as_deref()
            .is_some_and(|actor| !looks_like_team_actor(actor));

    GithubRepositoryMaintainerConcentrationSignals {
        authority_actor_count: authority_actors.len(),
        authority_actors,
        activity_actor_count: activity_actors.len(),
        activity_actors,
        effective_maintainer_actor_count: effective_maintainer_actors.len(),
        effective_maintainer_actors,
        actor_roles: actor_roles
            .into_iter()
            .map(|(actor, roles)| GithubMaintainerActorRoles {
                actor,
                roles: roles.into_iter().collect(),
            })
            .collect(),
        single_active_maintainer_risk,
        single_active_maintainer,
        risk_basis,
    }
}

fn infer_github_maintenance_assessment(
    metadata: &GithubRepositoryMetadata,
    recent_activity: &GithubRepositoryRecentActivity,
    cutoffs: &GithubActivityCutoffs,
) -> GithubMaintenanceAssessment {
    if metadata.is_archived {
        return GithubMaintenanceAssessment {
            status: GithubMaintenanceStatus::Archived,
            reasons: vec!["repository_archived".to_owned()],
        };
    }

    let pushed_within_90d = metadata
        .pushed_at
        .as_deref()
        .is_some_and(|pushed_at| pushed_at >= cutoffs.commit_window_start.as_str());
    let pushed_within_365d = metadata
        .pushed_at
        .as_deref()
        .is_some_and(|pushed_at| pushed_at >= cutoffs.release_window_start.as_str());

    let mut reasons = Vec::new();
    if pushed_within_90d {
        reasons.push("recent_push_within_90d".to_owned());
    }
    if recent_activity.recent_default_branch_commit_count_90d > 0 {
        reasons.push("recent_default_branch_commits".to_owned());
    }
    if recent_activity.recent_merged_pull_request_count_180d > 0 {
        reasons.push("recent_merged_pull_requests".to_owned());
    }
    if recent_activity.recent_release_count_365d > 0 {
        reasons.push("recent_releases".to_owned());
    }

    let status = if pushed_within_90d
        || recent_activity.recent_default_branch_commit_count_90d > 0
        || recent_activity.recent_merged_pull_request_count_180d > 0
        || recent_activity.recent_release_count_365d > 0
    {
        GithubMaintenanceStatus::Active
    } else if pushed_within_365d {
        reasons.push("push_within_365d_without_other_recent_signals".to_owned());
        GithubMaintenanceStatus::LowActivity
    } else {
        reasons.push("no_recent_activity_signals".to_owned());
        GithubMaintenanceStatus::Dormant
    };

    GithubMaintenanceAssessment { status, reasons }
}

fn first_non_author_issue_response_hours(issue: &GithubGraphqlIssue) -> Option<u64> {
    let issue_author = issue
        .author
        .as_ref()
        .map(|author| normalize_github_login(&author.login));

    issue.comments.nodes.iter().find_map(|comment| {
        let comment_author = comment
            .author
            .as_ref()
            .map(|author| author.login.as_str())?;
        if issue_author.as_deref() == Some(normalize_github_login(comment_author).as_str()) {
            return None;
        }
        duration_hours_between(&issue.created_at, &comment.created_at)
    })
}

fn first_maintainer_issue_response_hours(
    issue: &GithubGraphqlIssue,
    maintainer_logins: &BTreeSet<String>,
) -> Option<u64> {
    let issue_author = issue
        .author
        .as_ref()
        .map(|author| normalize_github_login(&author.login));

    issue.comments.nodes.iter().find_map(|comment| {
        let comment_author = comment
            .author
            .as_ref()
            .map(|author| author.login.as_str())?;
        let normalized_comment_author = normalize_github_login(comment_author);
        if issue_author.as_deref() == Some(normalized_comment_author.as_str()) {
            return None;
        }
        if !maintainer_logins.contains(&normalized_comment_author) {
            return None;
        }
        duration_hours_between(&issue.created_at, &comment.created_at)
    })
}

fn duration_hours_between(start: &str, end: &str) -> Option<u64> {
    let start = parse_github_timestamp(start).ok()?;
    let end = parse_github_timestamp(end).ok()?;
    let hours = (end - start).whole_hours();
    if hours < 0 { None } else { Some(hours as u64) }
}

fn parse_github_timestamp(timestamp: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(timestamp, &Rfc3339)
        .with_context(|| format!("invalid GitHub timestamp {timestamp}"))
}

fn median_u64(mut values: Vec<u64>) -> Option<u64> {
    if values.is_empty() {
        return None;
    }

    values.sort_unstable();
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[middle])
    } else {
        Some((values[middle - 1] + values[middle]) / 2)
    }
}

fn normalize_github_login(login: &str) -> String {
    login.trim().trim_start_matches('@').to_ascii_lowercase()
}

fn add_actor_roles(
    actor_roles: &mut BTreeMap<String, BTreeSet<String>>,
    actors: &[String],
    role: &str,
) {
    for actor in actors {
        let normalized = normalize_github_login(actor);
        if normalized.is_empty() {
            continue;
        }
        actor_roles
            .entry(normalized)
            .or_default()
            .insert(role.to_owned());
    }
}

fn looks_like_team_actor(actor: &str) -> bool {
    actor.contains('/')
}

fn normalized_github_logins(values: &[String]) -> BTreeSet<String> {
    values
        .iter()
        .map(String::as_str)
        .map(normalize_github_login)
        .filter(|login| !login.is_empty())
        .collect()
}

fn extract_github_handles(text: &str) -> Vec<String> {
    let mut handles = BTreeSet::new();

    for token in text.split_whitespace() {
        let token = token.trim_start_matches(|character: char| {
            !character.is_ascii_alphanumeric() && character != '@'
        });
        let Some(handle) = token.strip_prefix('@') else {
            continue;
        };
        let cleaned = handle
            .trim_matches(|character: char| {
                !character.is_ascii_alphanumeric()
                    && character != '-'
                    && character != '_'
                    && character != '.'
                    && character != '/'
            })
            .trim_end_matches('/');
        if cleaned.is_empty() {
            continue;
        }
        handles.insert(format!("@{cleaned}"));
    }

    handles.into_iter().collect()
}

fn extract_email_addresses(text: &str) -> Vec<String> {
    let mut emails = BTreeSet::new();

    for token in text.split_whitespace() {
        let candidate = token.trim_matches(|character: char| {
            !character.is_ascii_alphanumeric()
                && character != '@'
                && character != '.'
                && character != '_'
                && character != '-'
                && character != '+'
        });
        let Some((local_part, domain)) = candidate.split_once('@') else {
            continue;
        };
        if local_part.is_empty() || domain.is_empty() || !domain.contains('.') {
            continue;
        }
        emails.insert(candidate.to_ascii_lowercase());
    }

    emails.into_iter().collect()
}

fn sorted_unique_strings<I>(items: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    items
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn sorted_github_maintenance_status_counts(
    counts: &BTreeMap<GithubMaintenanceStatus, usize>,
) -> Vec<GithubMaintenanceStatusCount> {
    counts
        .iter()
        .map(|(status, repo_count)| GithubMaintenanceStatusCount {
            status: *status,
            repo_count: *repo_count,
        })
        .collect()
}

fn write_github_repository_inspection_record(
    output_dir: &Path,
    record: &GithubRepositoryInspectionRecord,
    overwrite: bool,
) -> Result<bool> {
    let output_path = github_repository_output_path(output_dir, &record.requested_repo_slug);
    if output_path.exists() && !overwrite {
        return Ok(false);
    }

    write_json_atomic(&output_path, record)?;

    Ok(true)
}

fn github_repository_output_path(output_dir: &Path, repo_slug: &str) -> PathBuf {
    let (owner, repo) = repo_slug
        .split_once('/')
        .unwrap_or(("unknown-owner", repo_slug));
    output_dir.join(owner).join(format!("{repo}.json"))
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryInspectionSummary {
    analyzed_input_dir: String,
    output_dir: String,
    repo_limit: usize,
    commit_window_start: String,
    pull_request_window_start: String,
    release_window_start: String,
    open_pull_request_sample_size: usize,
    open_issue_sample_size: usize,
    issue_comment_sample_size: usize,
    total_candidate_package_records: usize,
    total_candidate_repositories: usize,
    selected_package_records: usize,
    selected_repositories: usize,
    inspected_repositories: usize,
    skipped_repositories: usize,
    repos_with_explicit_maintainers: usize,
    repos_with_recent_merge_actors: usize,
    repos_with_recent_release_authors: usize,
    repos_with_recent_commit_authors: usize,
    repos_with_security_policy: usize,
    repos_with_open_pull_requests: usize,
    repos_with_open_issues: usize,
    repos_with_non_author_issue_responses: usize,
    repos_with_maintainer_issue_responses: usize,
    repos_with_single_active_maintainer_risk: usize,
    maintenance_status_counts: Vec<GithubMaintenanceStatusCount>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubMaintenanceStatusCount {
    status: GithubMaintenanceStatus,
    repo_count: usize,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum GithubMaintenanceStatus {
    Active,
    LowActivity,
    Dormant,
    Archived,
    Missing,
}

impl GithubMaintenanceStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::LowActivity => "low_activity",
            Self::Dormant => "dormant",
            Self::Archived => "archived",
            Self::Missing => "missing",
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryInspectionRecord {
    requested_repo_slug: String,
    requested_repo_url: String,
    package_count: usize,
    package_refs: Vec<GithubRepoPackageRef>,
    maintenance_assessment: GithubMaintenanceAssessment,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_metadata: Option<GithubRepositoryMetadata>,
    recent_activity: GithubRepositoryRecentActivity,
    responsiveness_signals: GithubRepositoryResponsivenessSignals,
    maintainer_signals: GithubRepositoryMaintainerSignals,
    maintainer_concentration_signals: GithubRepositoryMaintainerConcentrationSignals,
    security_signals: GithubRepositorySecuritySignals,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct GithubRepoPackageRef {
    input_name: String,
    package_id: String,
    homepage: String,
    normalized_github_url: String,
    url_kind: GithubUrlKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubMaintenanceAssessment {
    status: GithubMaintenanceStatus,
    reasons: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryMetadata {
    resolved_repo_slug: String,
    resolved_repo_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    homepage_url: Option<String>,
    is_archived: bool,
    is_fork: bool,
    is_private: bool,
    created_at: String,
    updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pushed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_branch: Option<String>,
    stargazer_count: usize,
    fork_count: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryRecentActivity {
    recent_default_branch_commit_count_90d: usize,
    recent_commit_author_logins_90d: Vec<String>,
    recent_merged_pull_request_count_180d: usize,
    recent_merge_logins_180d: Vec<String>,
    recent_pull_request_author_logins_180d: Vec<String>,
    recent_release_count_365d: usize,
    recent_release_author_logins_365d: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_merged_pull_request_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_release_at: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryResponsivenessSignals {
    open_pull_request_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    oldest_open_pull_request_created_at: Option<String>,
    open_issue_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    oldest_open_issue_created_at: Option<String>,
    sampled_merged_pull_requests_180d: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_time_to_merge_hours_180d: Option<u64>,
    sampled_open_issues: usize,
    issues_with_non_author_response_sampled: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_time_to_first_non_author_response_hours_open_issues_sampled: Option<u64>,
    issues_with_maintainer_response_sampled: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_time_to_first_maintainer_response_hours_open_issues_sampled: Option<u64>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryMaintainerSignals {
    explicit_maintainer_handles: Vec<String>,
    explicit_maintainer_files: Vec<String>,
    maintainer_candidates: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositoryMaintainerConcentrationSignals {
    authority_actor_count: usize,
    authority_actors: Vec<String>,
    activity_actor_count: usize,
    activity_actors: Vec<String>,
    effective_maintainer_actor_count: usize,
    effective_maintainer_actors: Vec<String>,
    actor_roles: Vec<GithubMaintainerActorRoles>,
    single_active_maintainer_risk: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    single_active_maintainer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    risk_basis: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubMaintainerActorRoles {
    actor: String,
    roles: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubRepositorySecuritySignals {
    #[serde(skip_serializing_if = "Option::is_none")]
    security_policy_url: Option<String>,
    security_policy_files: Vec<String>,
    security_contact_handles: Vec<String>,
    security_contact_emails: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct GithubRepoInput {
    requested_repo_slug: String,
    requested_repo_url: String,
    package_refs: Vec<GithubRepoPackageRef>,
}

#[derive(Debug, PartialEq, Eq)]
struct GithubActivityCutoffs {
    commit_window_start: String,
    pull_request_window_start: String,
    release_window_start: String,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlEnvelope {
    data: GithubGraphqlData,
    #[serde(default)]
    errors: Vec<GithubGraphqlError>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlData {
    repository: Option<GithubGraphqlRepository>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlRepository {
    #[serde(rename = "nameWithOwner")]
    name_with_owner: String,
    url: String,
    #[serde(rename = "homepageUrl")]
    homepage_url: Option<String>,
    #[serde(rename = "securityPolicyUrl")]
    security_policy_url: Option<String>,
    #[serde(rename = "isArchived")]
    is_archived: bool,
    #[serde(rename = "isFork")]
    is_fork: bool,
    #[serde(rename = "isPrivate")]
    is_private: bool,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    #[serde(rename = "pushedAt")]
    pushed_at: Option<String>,
    #[serde(rename = "stargazerCount")]
    stargazer_count: usize,
    #[serde(rename = "forkCount")]
    fork_count: usize,
    #[serde(rename = "defaultBranchRef")]
    default_branch_ref: Option<GithubGraphqlBranchRef>,
    #[serde(rename = "mergedPullRequests")]
    merged_pull_requests: GithubGraphqlPullRequestConnection,
    #[serde(rename = "openPullRequests")]
    open_pull_requests: GithubGraphqlPullRequestConnection,
    #[serde(rename = "openIssues")]
    open_issues: GithubGraphqlIssueConnection,
    releases: GithubGraphqlReleaseConnection,
    #[serde(rename = "rootCodeowners")]
    root_codeowners: Option<GithubGraphqlBlob>,
    #[serde(rename = "githubCodeowners")]
    github_codeowners: Option<GithubGraphqlBlob>,
    #[serde(rename = "docsCodeowners")]
    docs_codeowners: Option<GithubGraphqlBlob>,
    #[serde(rename = "rootMaintainers")]
    root_maintainers: Option<GithubGraphqlBlob>,
    #[serde(rename = "githubMaintainers")]
    github_maintainers: Option<GithubGraphqlBlob>,
    #[serde(rename = "rootSecurity")]
    root_security: Option<GithubGraphqlBlob>,
    #[serde(rename = "githubSecurity")]
    github_security: Option<GithubGraphqlBlob>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlBranchRef {
    name: String,
    target: Option<GithubGraphqlBranchTarget>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlBranchTarget {
    history: GithubGraphqlCommitHistory,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlCommitHistory {
    #[serde(rename = "totalCount")]
    total_count: usize,
    nodes: Vec<GithubGraphqlCommit>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlCommit {
    author: Option<GithubGraphqlCommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlCommitAuthor {
    user: Option<GithubGraphqlActor>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlPullRequestConnection {
    #[serde(rename = "totalCount", default)]
    total_count: usize,
    nodes: Vec<GithubGraphqlPullRequest>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlPullRequest {
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "mergedAt")]
    merged_at: Option<String>,
    author: Option<GithubGraphqlActor>,
    #[serde(rename = "mergedBy")]
    merged_by: Option<GithubGraphqlActor>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlIssueConnection {
    #[serde(rename = "totalCount")]
    total_count: usize,
    nodes: Vec<GithubGraphqlIssue>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlIssue {
    #[serde(rename = "createdAt")]
    created_at: String,
    author: Option<GithubGraphqlActor>,
    comments: GithubGraphqlIssueCommentConnection,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlIssueCommentConnection {
    nodes: Vec<GithubGraphqlIssueComment>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlIssueComment {
    #[serde(rename = "createdAt")]
    created_at: String,
    author: Option<GithubGraphqlActor>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlReleaseConnection {
    nodes: Vec<GithubGraphqlRelease>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlRelease {
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "isDraft")]
    is_draft: bool,
    author: Option<GithubGraphqlActor>,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlActor {
    login: String,
}

#[derive(Debug, Deserialize)]
struct GithubGraphqlBlob {
    text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    #[test]
    fn extracts_github_handles_from_maintainer_files() {
        let handles = extract_github_handles(
            "\
* @org/team @maintainer-one
docs/* @docs-owner
Ignore email maintainer@example.com and punctuation (@wrapped-user),
",
        );

        assert_eq!(
            handles,
            vec![
                "@docs-owner".to_owned(),
                "@maintainer-one".to_owned(),
                "@org/team".to_owned(),
                "@wrapped-user".to_owned(),
            ]
        );
    }

    #[test]
    fn extracts_email_addresses_from_security_policy() {
        let emails = extract_email_addresses(
            "Report issues to Security@example.com, team+vulns@intel.com, or https://example.com.",
        );
        assert_eq!(
            emails,
            vec![
                "security@example.com".to_owned(),
                "team+vulns@intel.com".to_owned(),
            ]
        );
    }

    #[test]
    fn groups_canonical_github_repo_inputs_case_insensitively() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("pipeline/steps/04-github-homepages");
        fs::create_dir_all(input_dir.join("ubuntu-jammy")).unwrap();
        fs::create_dir_all(input_dir.join("debian-bookworm")).unwrap();
        fs::write(
            input_dir.join("ubuntu-jammy/pkg-a@1.0.json"),
            r#"
{
  "package_id": "pkg-a@1.0",
  "input_name": "ubuntu-jammy",
  "homepage": "https://github.com/Example/Repo",
  "normalized_github_url": "https://github.com/Example/Repo",
  "canonical_repo_url": "https://github.com/Example/Repo",
  "canonical_repo_slug": "Example/Repo",
  "url_kind": "repo"
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("debian-bookworm/pkg-b@2.0.json"),
            r#"
{
  "package_id": "pkg-b@2.0",
  "input_name": "debian-bookworm",
  "homepage": "https://github.com/example/repo",
  "normalized_github_url": "https://github.com/example/repo",
  "canonical_repo_url": "https://github.com/example/repo",
  "canonical_repo_slug": "example/repo",
  "url_kind": "repo"
}
"#,
        )
        .unwrap();

        let repos = load_github_repo_inputs(&input_dir).unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].requested_repo_slug, "example/repo");
        assert_eq!(repos[0].package_refs.len(), 2);
    }

    #[test]
    fn infers_github_maintenance_status_from_recent_signals() {
        let cutoffs = GithubActivityCutoffs {
            commit_window_start: "2025-01-01T00:00:00Z".to_owned(),
            pull_request_window_start: "2024-10-01T00:00:00Z".to_owned(),
            release_window_start: "2024-04-01T00:00:00Z".to_owned(),
        };
        let metadata = GithubRepositoryMetadata {
            resolved_repo_slug: "example/repo".to_owned(),
            resolved_repo_url: "https://github.com/example/repo".to_owned(),
            homepage_url: None,
            is_archived: false,
            is_fork: false,
            is_private: false,
            created_at: "2020-01-01T00:00:00Z".to_owned(),
            updated_at: "2025-03-01T00:00:00Z".to_owned(),
            pushed_at: Some("2025-03-01T00:00:00Z".to_owned()),
            default_branch: Some("main".to_owned()),
            stargazer_count: 10,
            fork_count: 2,
        };
        let recent_activity = GithubRepositoryRecentActivity {
            recent_default_branch_commit_count_90d: 4,
            recent_commit_author_logins_90d: vec!["@unused".trim_start_matches('@').to_owned()],
            recent_merged_pull_request_count_180d: 1,
            recent_merge_logins_180d: vec!["merger".to_owned()],
            recent_pull_request_author_logins_180d: vec!["author".to_owned()],
            recent_release_count_365d: 0,
            recent_release_author_logins_365d: Vec::new(),
            latest_merged_pull_request_at: Some("2025-02-01T00:00:00Z".to_owned()),
            latest_release_at: None,
        };

        let assessment = infer_github_maintenance_assessment(&metadata, &recent_activity, &cutoffs);
        assert_eq!(assessment.status, GithubMaintenanceStatus::Active);

        let dormant = infer_github_maintenance_assessment(
            &GithubRepositoryMetadata {
                pushed_at: Some("2023-01-01T00:00:00Z".to_owned()),
                ..metadata
            },
            &GithubRepositoryRecentActivity {
                recent_default_branch_commit_count_90d: 0,
                recent_commit_author_logins_90d: Vec::new(),
                recent_merged_pull_request_count_180d: 0,
                recent_merge_logins_180d: Vec::new(),
                recent_pull_request_author_logins_180d: Vec::new(),
                recent_release_count_365d: 0,
                recent_release_author_logins_365d: Vec::new(),
                latest_merged_pull_request_at: None,
                latest_release_at: None,
            },
            &cutoffs,
        );
        assert_eq!(dormant.status, GithubMaintenanceStatus::Dormant);
    }

    #[test]
    fn computes_issue_response_hours() {
        let issue = GithubGraphqlIssue {
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            author: Some(GithubGraphqlActor {
                login: "reporter".to_owned(),
            }),
            comments: GithubGraphqlIssueCommentConnection {
                nodes: vec![
                    GithubGraphqlIssueComment {
                        created_at: "2026-01-01T01:00:00Z".to_owned(),
                        author: Some(GithubGraphqlActor {
                            login: "reporter".to_owned(),
                        }),
                    },
                    GithubGraphqlIssueComment {
                        created_at: "2026-01-01T05:00:00Z".to_owned(),
                        author: Some(GithubGraphqlActor {
                            login: "maintainer".to_owned(),
                        }),
                    },
                    GithubGraphqlIssueComment {
                        created_at: "2026-01-01T06:00:00Z".to_owned(),
                        author: Some(GithubGraphqlActor {
                            login: "other".to_owned(),
                        }),
                    },
                ],
            },
        };
        let maintainers = BTreeSet::from(["maintainer".to_owned()]);

        assert_eq!(first_non_author_issue_response_hours(&issue), Some(5));
        assert_eq!(
            first_maintainer_issue_response_hours(&issue, &maintainers),
            Some(5)
        );
    }

    #[test]
    fn computes_even_median_hours() {
        assert_eq!(median_u64(vec![20, 10, 30, 40]), Some(25));
    }

    #[test]
    fn flags_single_active_maintainer_risk_from_authority_actor() {
        let maintainer_signals = GithubRepositoryMaintainerSignals {
            explicit_maintainer_handles: vec!["@solo".to_owned()],
            explicit_maintainer_files: vec!["CODEOWNERS".to_owned()],
            maintainer_candidates: vec!["@solo".to_owned()],
        };
        let recent_activity = GithubRepositoryRecentActivity {
            recent_default_branch_commit_count_90d: 3,
            recent_commit_author_logins_90d: vec!["solo".to_owned(), "contributor".to_owned()],
            recent_merged_pull_request_count_180d: 0,
            recent_merge_logins_180d: Vec::new(),
            recent_pull_request_author_logins_180d: Vec::new(),
            recent_release_count_365d: 1,
            recent_release_author_logins_365d: vec!["solo".to_owned()],
            latest_merged_pull_request_at: None,
            latest_release_at: Some("2026-01-01T00:00:00Z".to_owned()),
        };

        let signals =
            github_maintainer_concentration_signals(&maintainer_signals, &recent_activity, false);
        assert_eq!(signals.authority_actor_count, 1);
        assert_eq!(signals.activity_actor_count, 2);
        assert!(signals.single_active_maintainer_risk);
        assert_eq!(signals.single_active_maintainer.as_deref(), Some("solo"));
        assert_eq!(signals.risk_basis.as_deref(), Some("authority_actors"));
    }

    #[test]
    fn does_not_flag_team_handle_as_single_active_maintainer() {
        let maintainer_signals = GithubRepositoryMaintainerSignals {
            explicit_maintainer_handles: vec!["@org/team".to_owned()],
            explicit_maintainer_files: vec!["CODEOWNERS".to_owned()],
            maintainer_candidates: vec!["@org/team".to_owned()],
        };
        let recent_activity = GithubRepositoryRecentActivity {
            recent_default_branch_commit_count_90d: 0,
            recent_commit_author_logins_90d: Vec::new(),
            recent_merged_pull_request_count_180d: 0,
            recent_merge_logins_180d: Vec::new(),
            recent_pull_request_author_logins_180d: Vec::new(),
            recent_release_count_365d: 0,
            recent_release_author_logins_365d: Vec::new(),
            latest_merged_pull_request_at: None,
            latest_release_at: None,
        };

        let signals =
            github_maintainer_concentration_signals(&maintainer_signals, &recent_activity, false);
        assert_eq!(
            signals.single_active_maintainer.as_deref(),
            Some("org/team")
        );
        assert!(!signals.single_active_maintainer_risk);
    }
}
