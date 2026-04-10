use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::pipeline::common::{write_input_scoped_json, write_json_atomic};
use crate::pipeline::schema::{GithubUrlKind, NormalizedGithubHomepageRecord, PackageRecord};

/// Normalize GitHub homepage URLs into canonical GitHub owner or repository URLs.
pub(crate) fn run(input_dir: &Path, output_dir: &Path, overwrite: bool) -> Result<()> {
    let mut total_package_records = 0usize;
    let mut packages_with_github_homepage = 0usize;
    let mut packages_with_canonical_repo_url = 0usize;
    let mut stale_records = 0usize;
    let mut written = 0usize;
    let mut skipped = 0usize;
    let mut unique_normalized_github_urls = BTreeSet::new();
    let mut unique_canonical_repo_urls = BTreeSet::new();
    let mut kind_counts = BTreeMap::<GithubUrlKind, usize>::new();
    let mut input_summaries = Vec::new();

    for entry in fs::read_dir(input_dir)
        .with_context(|| format!("failed to read input directory {}", input_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let input_name = entry.file_name().to_string_lossy().into_owned();
        let mut input_total = 0usize;
        let mut input_github = 0usize;
        let mut input_repo = 0usize;
        let mut input_stale = 0usize;
        let mut input_written = 0usize;
        let mut input_skipped = 0usize;

        for package_entry in fs::read_dir(&path)
            .with_context(|| format!("failed to read package directory {}", path.display()))?
        {
            let package_entry = package_entry?;
            let package_path = package_entry.path();
            if package_path.extension().and_then(OsStr::to_str) != Some("json") {
                continue;
            }

            let file = File::open(&package_path).with_context(|| {
                format!("failed to open package record {}", package_path.display())
            })?;
            let record: PackageRecord = serde_json::from_reader(BufReader::new(file))
                .with_context(|| {
                    format!("failed to parse package record {}", package_path.display())
                })?;

            total_package_records += 1;
            input_total += 1;

            let Some(homepage) = record.homepage.as_deref().map(str::trim) else {
                continue;
            };
            if homepage.is_empty() {
                continue;
            }

            let Some(normalized) = normalize_github_homepage(homepage) else {
                continue;
            };

            packages_with_github_homepage += 1;
            input_github += 1;
            unique_normalized_github_urls.insert(normalized.normalized_github_url.clone());
            *kind_counts.entry(normalized.url_kind).or_insert(0) += 1;

            if let Some(canonical_repo_url) = normalized.canonical_repo_url.as_ref() {
                packages_with_canonical_repo_url += 1;
                input_repo += 1;
                unique_canonical_repo_urls.insert(canonical_repo_url.clone());
            }

            if normalized.stale == Some(true) {
                stale_records += 1;
                input_stale += 1;
            }

            let output_record = NormalizedGithubHomepageRecord {
                package_id: record.package_id.clone(),
                input_name: input_name.clone(),
                homepage: homepage.to_owned(),
                normalized_github_url: normalized.normalized_github_url,
                canonical_repo_url: normalized.canonical_repo_url,
                canonical_repo_slug: normalized.canonical_repo_slug,
                url_kind: normalized.url_kind,
                stale: normalized.stale,
            };

            if write_input_scoped_json(
                output_dir,
                &input_name,
                &record.package_id,
                &output_record,
                overwrite,
            )? {
                written += 1;
                input_written += 1;
            } else {
                skipped += 1;
                input_skipped += 1;
            }
        }

        input_summaries.push(InputGithubHomepageSummary {
            input_name,
            total_package_records: input_total,
            packages_with_github_homepage: input_github,
            packages_with_canonical_repo_url: input_repo,
            stale_records: input_stale,
            written_records: input_written,
            skipped_records: input_skipped,
        });
    }

    input_summaries.sort_by(|left, right| left.input_name.cmp(&right.input_name));
    let summary = GithubHomepageNormalizationSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        output_dir: output_dir.display().to_string(),
        total_package_records,
        packages_with_github_homepage,
        packages_with_canonical_repo_url,
        stale_records,
        unique_normalized_github_urls: unique_normalized_github_urls.len(),
        unique_canonical_repo_urls: unique_canonical_repo_urls.len(),
        written_records: written,
        skipped_records: skipped,
        kind_counts: sorted_github_url_kind_counts(&kind_counts),
        input_summaries,
    };

    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "total_package_records={} packages_with_github_homepage={} packages_with_canonical_repo_url={} stale_records={} unique_normalized_github_urls={} unique_canonical_repo_urls={} written_records={} skipped_records={} output_dir={}",
        summary.total_package_records,
        summary.packages_with_github_homepage,
        summary.packages_with_canonical_repo_url,
        summary.stale_records,
        summary.unique_normalized_github_urls,
        summary.unique_canonical_repo_urls,
        summary.written_records,
        summary.skipped_records,
        output_dir.display()
    );

    for item in summary.kind_counts.iter().take(10) {
        println!(
            "kind_count kind={} record_count={}",
            item.kind.as_str(),
            item.record_count
        );
    }

    Ok(())
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubHomepageNormalizationSummary {
    analyzed_input_dir: String,
    output_dir: String,
    total_package_records: usize,
    packages_with_github_homepage: usize,
    packages_with_canonical_repo_url: usize,
    stale_records: usize,
    unique_normalized_github_urls: usize,
    unique_canonical_repo_urls: usize,
    written_records: usize,
    skipped_records: usize,
    kind_counts: Vec<GithubUrlKindCount>,
    input_summaries: Vec<InputGithubHomepageSummary>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct InputGithubHomepageSummary {
    input_name: String,
    total_package_records: usize,
    packages_with_github_homepage: usize,
    packages_with_canonical_repo_url: usize,
    stale_records: usize,
    written_records: usize,
    skipped_records: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct GithubUrlKindCount {
    kind: GithubUrlKind,
    record_count: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct NormalizedGithubHomepage {
    normalized_github_url: String,
    canonical_repo_url: Option<String>,
    canonical_repo_slug: Option<String>,
    url_kind: GithubUrlKind,
    stale: Option<bool>,
}

fn normalize_github_homepage(homepage: &str) -> Option<NormalizedGithubHomepage> {
    let parsed = parse_url_parts(homepage)?;
    let host = parsed.host.as_str();
    let segments = parsed.path_segments();

    match host {
        "github.com" | "www.github.com" => normalize_github_dot_com_url(segments),
        "wiki.github.com" => normalize_legacy_github_wiki_url(segments),
        _ if host.ends_with(".github.io") => normalize_github_pages_url(host, segments),
        _ if host.ends_with(".github.com") => normalize_legacy_github_pages_url(host, segments),
        _ => None,
    }
}

fn normalize_github_dot_com_url(segments: Vec<&str>) -> Option<NormalizedGithubHomepage> {
    match segments.as_slice() {
        [] => None,
        [owner] => Some(NormalizedGithubHomepage {
            normalized_github_url: format!("https://github.com/{owner}"),
            canonical_repo_url: None,
            canonical_repo_slug: None,
            url_kind: GithubUrlKind::Owner,
            stale: None,
        }),
        [owner, repo, ..] => normalized_github_repo_record(owner, repo, GithubUrlKind::Repo, None),
    }
}

fn normalize_legacy_github_wiki_url(segments: Vec<&str>) -> Option<NormalizedGithubHomepage> {
    match segments.as_slice() {
        [owner, repo, ..] => {
            normalized_github_repo_record(owner, repo, GithubUrlKind::LegacyWiki, Some(true))
        }
        _ => None,
    }
}

fn normalize_github_pages_url(host: &str, segments: Vec<&str>) -> Option<NormalizedGithubHomepage> {
    let owner = host.strip_suffix(".github.io")?;
    match segments.as_slice() {
        [] => Some(NormalizedGithubHomepage {
            normalized_github_url: format!("https://github.com/{owner}"),
            canonical_repo_url: None,
            canonical_repo_slug: None,
            url_kind: GithubUrlKind::PagesRoot,
            stale: None,
        }),
        [project, ..] => {
            normalized_github_repo_record(owner, project, GithubUrlKind::PagesProject, None)
        }
    }
}

fn normalize_legacy_github_pages_url(
    host: &str,
    segments: Vec<&str>,
) -> Option<NormalizedGithubHomepage> {
    let owner = host.strip_suffix(".github.com")?;
    if owner.is_empty() || owner == "www" || owner == "wiki" {
        return None;
    }

    match segments.as_slice() {
        [] => Some(NormalizedGithubHomepage {
            normalized_github_url: format!("https://github.com/{owner}"),
            canonical_repo_url: None,
            canonical_repo_slug: None,
            url_kind: GithubUrlKind::LegacyPagesRoot,
            stale: Some(true),
        }),
        [project, ..] => normalized_github_repo_record(
            owner,
            project,
            GithubUrlKind::LegacyPagesProject,
            Some(true),
        ),
    }
}

fn normalized_github_repo_record(
    owner: &str,
    repo: &str,
    url_kind: GithubUrlKind,
    stale: Option<bool>,
) -> Option<NormalizedGithubHomepage> {
    let owner = owner.trim().trim_matches('/');
    let repo = repo
        .trim()
        .trim_matches('/')
        .strip_suffix(".git")
        .unwrap_or(repo);
    if owner.is_empty() || repo.is_empty() {
        return None;
    }

    let canonical_repo_slug = format!("{owner}/{repo}");
    let canonical_repo_url = format!("https://github.com/{canonical_repo_slug}");

    Some(NormalizedGithubHomepage {
        normalized_github_url: canonical_repo_url.clone(),
        canonical_repo_url: Some(canonical_repo_url),
        canonical_repo_slug: Some(canonical_repo_slug),
        url_kind,
        stale,
    })
}

fn sorted_github_url_kind_counts(
    counts: &BTreeMap<GithubUrlKind, usize>,
) -> Vec<GithubUrlKindCount> {
    counts
        .iter()
        .map(|(kind, record_count)| GithubUrlKindCount {
            kind: *kind,
            record_count: *record_count,
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrlParts {
    host: String,
    path: String,
}

impl ParsedUrlParts {
    fn path_segments(&self) -> Vec<&str> {
        self.path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect()
    }
}

fn parse_url_parts(url: &str) -> Option<ParsedUrlParts> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_scheme = match trimmed.split_once("://") {
        Some((_, remainder)) => remainder,
        None => trimmed,
    };
    let without_query = without_scheme.split(['?', '#']).next().unwrap_or_default();
    if without_query.is_empty() {
        return None;
    }

    let (authority, path) = match without_query.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (without_query, String::new()),
    };
    if authority.is_empty() {
        return None;
    }

    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host_port)| host_port)
        .unwrap_or(authority);
    let host = if let Some(remainder) = host_port.strip_prefix('[') {
        remainder.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    Some(ParsedUrlParts { host, path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_github_repo_homepages_to_repo_roots() {
        assert_eq!(
            normalize_github_homepage("https://github.com/OpenPrinting/cups/"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/OpenPrinting/cups".to_owned(),
                canonical_repo_url: Some("https://github.com/OpenPrinting/cups".to_owned()),
                canonical_repo_slug: Some("OpenPrinting/cups".to_owned()),
                url_kind: GithubUrlKind::Repo,
                stale: None,
            })
        );
        assert_eq!(
            normalize_github_homepage("https://github.com/google/mozc.git"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/google/mozc".to_owned(),
                canonical_repo_url: Some("https://github.com/google/mozc".to_owned()),
                canonical_repo_slug: Some("google/mozc".to_owned()),
                url_kind: GithubUrlKind::Repo,
                stale: None,
            })
        );
        assert_eq!(
            normalize_github_homepage("https://github.com/libfuse/libfuse/wiki"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/libfuse/libfuse".to_owned(),
                canonical_repo_url: Some("https://github.com/libfuse/libfuse".to_owned()),
                canonical_repo_slug: Some("libfuse/libfuse".to_owned()),
                url_kind: GithubUrlKind::Repo,
                stale: None,
            })
        );
    }

    #[test]
    fn normalizes_github_owner_and_pages_urls() {
        assert_eq!(
            normalize_github_homepage("https://github.com/beancount/"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/beancount".to_owned(),
                canonical_repo_url: None,
                canonical_repo_slug: None,
                url_kind: GithubUrlKind::Owner,
                stale: None,
            })
        );
        assert_eq!(
            normalize_github_homepage("https://lvc.github.io/abi-compliance-checker/"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/lvc/abi-compliance-checker".to_owned(),
                canonical_repo_url: Some(
                    "https://github.com/lvc/abi-compliance-checker".to_owned()
                ),
                canonical_repo_slug: Some("lvc/abi-compliance-checker".to_owned()),
                url_kind: GithubUrlKind::PagesProject,
                stale: None,
            })
        );
        assert_eq!(
            normalize_github_homepage("https://4ti2.github.io/"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/4ti2".to_owned(),
                canonical_repo_url: None,
                canonical_repo_slug: None,
                url_kind: GithubUrlKind::PagesRoot,
                stale: None,
            })
        );
    }

    #[test]
    fn marks_legacy_github_urls_stale() {
        assert_eq!(
            normalize_github_homepage("http://tschaume.github.com/ckon"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/tschaume/ckon".to_owned(),
                canonical_repo_url: Some("https://github.com/tschaume/ckon".to_owned()),
                canonical_repo_slug: Some("tschaume/ckon".to_owned()),
                url_kind: GithubUrlKind::LegacyPagesProject,
                stale: Some(true),
            })
        );
        assert_eq!(
            normalize_github_homepage("http://wiki.github.com/yav/pretty-show"),
            Some(NormalizedGithubHomepage {
                normalized_github_url: "https://github.com/yav/pretty-show".to_owned(),
                canonical_repo_url: Some("https://github.com/yav/pretty-show".to_owned()),
                canonical_repo_slug: Some("yav/pretty-show".to_owned()),
                url_kind: GithubUrlKind::LegacyWiki,
                stale: Some(true),
            })
        );
    }

    #[test]
    fn omits_false_stale_from_github_normalization_records() {
        let record = NormalizedGithubHomepageRecord {
            package_id: "pkg@1.0".to_owned(),
            input_name: "ubuntu-jammy".to_owned(),
            homepage: "https://github.com/example/project".to_owned(),
            normalized_github_url: "https://github.com/example/project".to_owned(),
            canonical_repo_url: Some("https://github.com/example/project".to_owned()),
            canonical_repo_slug: Some("example/project".to_owned()),
            url_kind: GithubUrlKind::Repo,
            stale: None,
        };

        let value = serde_json::to_value(&record).unwrap();
        assert!(value.get("stale").is_none());
    }
}
