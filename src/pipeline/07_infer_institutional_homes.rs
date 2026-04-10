use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pipeline::common::{normalize_url_host, write_json_atomic};

/// Infer likely institutional homes from inspected GitHub repository records.
pub(crate) fn run(input_dir: &Path, output_dir: &Path, overwrite: bool) -> Result<()> {
    let repo_inputs = load_github_repository_records(input_dir)?;
    let total_repository_records = repo_inputs.len();
    let total_package_refs = repo_inputs.iter().map(input_package_count).sum();
    let mut written_records = 0usize;
    let mut skipped_records = 0usize;
    let mut repos_with_owner_redirect = 0usize;
    let mut repos_with_homepage_domain_evidence = 0usize;
    let mut repos_with_security_contact_domain_evidence = 0usize;
    let mut institutions = BTreeMap::<String, InstitutionAggregateBuilder>::new();

    for repo_input in &repo_inputs {
        let record = infer_institutional_home(repo_input);
        if record.institution_inference.owner_redirected {
            repos_with_owner_redirect += 1;
        }
        if !record.institution_inference.homepage_domains.is_empty() {
            repos_with_homepage_domain_evidence += 1;
        }
        if !record
            .institution_inference
            .security_contact_domains
            .is_empty()
        {
            repos_with_security_contact_domain_evidence += 1;
        }

        aggregate_institution(&mut institutions, &record);
        if write_institutional_home_record(output_dir, &record, overwrite)? {
            written_records += 1;
        } else {
            skipped_records += 1;
        }
    }

    let institutions = sorted_institutions(&institutions);
    let institution_index = InstitutionalHomeIndex {
        analyzed_input_dir: input_dir.display().to_string(),
        output_dir: output_dir.display().to_string(),
        total_repository_records,
        total_package_refs,
        institution_count: institutions.len(),
        institutions,
    };
    let summary = InstitutionalHomeSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        output_dir: output_dir.display().to_string(),
        total_repository_records,
        total_package_refs,
        distinct_institutions: institution_index.institution_count,
        repos_with_owner_redirect,
        repos_with_homepage_domain_evidence,
        repos_with_security_contact_domain_evidence,
        written_records,
        skipped_records,
        top_institutions: institution_index
            .institutions
            .iter()
            .take(50)
            .map(|item| TopInstitutionSummary {
                institution_slug: item.institution_slug.clone(),
                repository_count: item.repository_count,
                package_count: item.package_count,
            })
            .collect(),
    };

    write_json_atomic(&output_dir.join("institutions.json"), &institution_index)?;
    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "total_repository_records={} total_package_refs={} distinct_institutions={} repos_with_owner_redirect={} repos_with_homepage_domain_evidence={} repos_with_security_contact_domain_evidence={} written_records={} skipped_records={} output_dir={}",
        summary.total_repository_records,
        summary.total_package_refs,
        summary.distinct_institutions,
        summary.repos_with_owner_redirect,
        summary.repos_with_homepage_domain_evidence,
        summary.repos_with_security_contact_domain_evidence,
        summary.written_records,
        summary.skipped_records,
        output_dir.display()
    );

    for item in summary.top_institutions.iter().take(10) {
        println!(
            "top_institution institution_slug={} repository_count={} package_count={}",
            item.institution_slug, item.repository_count, item.package_count
        );
    }

    Ok(())
}

#[derive(Debug, Deserialize)]
struct GithubRepositoryInspectionInputRecord {
    requested_repo_slug: String,
    requested_repo_url: String,
    #[serde(default)]
    package_count: usize,
    #[serde(default)]
    package_refs: Vec<InstitutionalPackageRef>,
    maintenance_assessment: GithubMaintenanceAssessmentInput,
    #[serde(default)]
    repo_metadata: Option<GithubRepositoryMetadataInput>,
    #[serde(default)]
    security_signals: GithubRepositorySecuritySignalsInput,
}

#[derive(Debug, Deserialize)]
struct GithubMaintenanceAssessmentInput {
    status: String,
}

#[derive(Debug, Deserialize)]
struct GithubRepositoryMetadataInput {
    resolved_repo_slug: String,
    resolved_repo_url: String,
    #[serde(default)]
    homepage_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GithubRepositorySecuritySignalsInput {
    #[serde(default)]
    security_contact_emails: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionalPackageRef {
    input_name: String,
    package_id: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct InstitutionalHomeRecord {
    requested_repo_slug: String,
    requested_repo_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_repo_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_repo_url: Option<String>,
    maintenance_status: String,
    package_count: usize,
    package_refs: Vec<InstitutionalPackageRef>,
    institution_inference: InstitutionalInference,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct InstitutionalInference {
    institution_slug: String,
    owner_source: String,
    requested_owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_owner: Option<String>,
    owner_redirected: bool,
    owner_aliases: Vec<String>,
    homepage_domains: Vec<String>,
    security_contact_domains: Vec<String>,
    evidence_sources: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionalHomeIndex {
    analyzed_input_dir: String,
    output_dir: String,
    total_repository_records: usize,
    total_package_refs: usize,
    institution_count: usize,
    institutions: Vec<InstitutionalAggregate>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionalHomeSummary {
    analyzed_input_dir: String,
    output_dir: String,
    total_repository_records: usize,
    total_package_refs: usize,
    distinct_institutions: usize,
    repos_with_owner_redirect: usize,
    repos_with_homepage_domain_evidence: usize,
    repos_with_security_contact_domain_evidence: usize,
    written_records: usize,
    skipped_records: usize,
    top_institutions: Vec<TopInstitutionSummary>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct TopInstitutionSummary {
    institution_slug: String,
    repository_count: usize,
    package_count: usize,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionalAggregate {
    institution_slug: String,
    repository_count: usize,
    package_count: usize,
    owner_aliases: Vec<String>,
    homepage_domains: Vec<InstitutionDomainCount>,
    security_contact_domains: Vec<InstitutionDomainCount>,
    maintenance_status_counts: Vec<InstitutionStatusCount>,
    repository_slug_samples: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionDomainCount {
    domain: String,
    repository_count: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct InstitutionStatusCount {
    status: String,
    repository_count: usize,
}

#[derive(Debug, Default)]
struct InstitutionAggregateBuilder {
    repository_count: usize,
    package_count: usize,
    owner_aliases: BTreeSet<String>,
    homepage_domains: BTreeMap<String, usize>,
    security_contact_domains: BTreeMap<String, usize>,
    maintenance_status_counts: BTreeMap<String, usize>,
    repository_slug_samples: BTreeSet<String>,
}

fn load_github_repository_records(
    input_dir: &Path,
) -> Result<Vec<GithubRepositoryInspectionInputRecord>> {
    let mut records = Vec::new();

    for entry in fs::read_dir(input_dir)
        .with_context(|| format!("failed to read input directory {}", input_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            for child in fs::read_dir(&path).with_context(|| {
                format!("failed to read repository directory {}", path.display())
            })? {
                let child = child?;
                let child_path = child.path();
                if is_json_record_path(&child_path) {
                    records.push(load_github_repository_record(&child_path)?);
                }
            }
            continue;
        }

        if is_json_record_path(&path) {
            records.push(load_github_repository_record(&path)?);
        }
    }

    records.sort_by(|left, right| left.requested_repo_slug.cmp(&right.requested_repo_slug));
    Ok(records)
}

fn is_json_record_path(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str) == Some("json")
        && path.file_name().and_then(OsStr::to_str) != Some("summary.json")
        && path.file_name().and_then(OsStr::to_str) != Some("institutions.json")
}

fn load_github_repository_record(path: &Path) -> Result<GithubRepositoryInspectionInputRecord> {
    let file = File::open(path)
        .with_context(|| format!("failed to open repository record {}", path.display()))?;
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("failed to parse repository record {}", path.display()))
}

fn infer_institutional_home(
    repo: &GithubRepositoryInspectionInputRecord,
) -> InstitutionalHomeRecord {
    let requested_owner = repo_owner_slug(&repo.requested_repo_slug);
    let resolved_repo_slug = repo
        .repo_metadata
        .as_ref()
        .map(|metadata| metadata.resolved_repo_slug.clone());
    let resolved_repo_url = repo
        .repo_metadata
        .as_ref()
        .map(|metadata| metadata.resolved_repo_url.clone());
    let resolved_owner = resolved_repo_slug.as_deref().map(repo_owner_slug);
    let institution_slug = resolved_owner
        .clone()
        .unwrap_or_else(|| requested_owner.clone());
    let owner_redirected = resolved_owner
        .as_ref()
        .map(|resolved_owner| resolved_owner != &requested_owner)
        .unwrap_or(false);
    let mut owner_aliases = BTreeSet::new();
    if owner_redirected {
        owner_aliases.insert(requested_owner.clone());
    }

    let homepage_domains = repo
        .repo_metadata
        .as_ref()
        .and_then(|metadata| metadata.homepage_url.as_deref())
        .and_then(institution_domain_from_url)
        .into_iter()
        .collect::<Vec<_>>();
    let security_contact_domains = repo
        .security_signals
        .security_contact_emails
        .iter()
        .filter_map(|email| institution_domain_from_email(email))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();

    let mut evidence_sources = vec![if resolved_owner.is_some() {
        "resolved_repo_owner".to_owned()
    } else {
        "requested_repo_owner".to_owned()
    }];
    if owner_redirected {
        evidence_sources.push("owner_redirect".to_owned());
    }
    if !homepage_domains.is_empty() {
        evidence_sources.push("homepage_domain".to_owned());
    }
    if !security_contact_domains.is_empty() {
        evidence_sources.push("security_contact_domain".to_owned());
    }

    InstitutionalHomeRecord {
        requested_repo_slug: repo.requested_repo_slug.clone(),
        requested_repo_url: repo.requested_repo_url.clone(),
        resolved_repo_slug,
        resolved_repo_url,
        maintenance_status: repo.maintenance_assessment.status.clone(),
        package_count: input_package_count(repo),
        package_refs: repo.package_refs.clone(),
        institution_inference: InstitutionalInference {
            institution_slug,
            owner_source: if resolved_owner.is_some() {
                "resolved_repo_owner".to_owned()
            } else {
                "requested_repo_owner".to_owned()
            },
            requested_owner,
            resolved_owner,
            owner_redirected,
            owner_aliases: owner_aliases.into_iter().collect(),
            homepage_domains,
            security_contact_domains,
            evidence_sources,
        },
    }
}

fn input_package_count(repo: &GithubRepositoryInspectionInputRecord) -> usize {
    repo.package_count.max(repo.package_refs.len())
}

fn repo_owner_slug(repo_slug: &str) -> String {
    repo_slug
        .split_once('/')
        .map(|(owner, _)| owner)
        .unwrap_or(repo_slug)
        .to_ascii_lowercase()
}

fn institution_domain_from_url(url: &str) -> Option<String> {
    let host = normalize_url_host(url)?;
    canonicalize_institution_domain(&host)
}

fn institution_domain_from_email(email: &str) -> Option<String> {
    let (_, domain) = email.trim().rsplit_once('@')?;
    canonicalize_institution_domain(domain)
}

fn canonicalize_institution_domain(domain: &str) -> Option<String> {
    let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }

    let without_www = normalized.strip_prefix("www.").unwrap_or(&normalized);
    if without_www == "github.com"
        || without_www == "github.io"
        || without_www.ends_with(".github.io")
    {
        return None;
    }

    Some(without_www.to_owned())
}

fn aggregate_institution(
    institutions: &mut BTreeMap<String, InstitutionAggregateBuilder>,
    record: &InstitutionalHomeRecord,
) {
    let aggregate = institutions
        .entry(record.institution_inference.institution_slug.clone())
        .or_default();
    aggregate.repository_count += 1;
    aggregate.package_count += record.package_count;
    aggregate
        .maintenance_status_counts
        .entry(record.maintenance_status.clone())
        .and_modify(|count| *count += 1)
        .or_insert(1);
    for alias in &record.institution_inference.owner_aliases {
        aggregate.owner_aliases.insert(alias.clone());
    }
    for domain in &record.institution_inference.homepage_domains {
        aggregate
            .homepage_domains
            .entry(domain.clone())
            .and_modify(|count| *count += 1)
            .or_insert(1);
    }
    for domain in &record.institution_inference.security_contact_domains {
        aggregate
            .security_contact_domains
            .entry(domain.clone())
            .and_modify(|count| *count += 1)
            .or_insert(1);
    }

    let repository_slug = record
        .resolved_repo_slug
        .clone()
        .unwrap_or_else(|| record.requested_repo_slug.clone());
    aggregate.repository_slug_samples.insert(repository_slug);
}

fn sorted_institutions(
    institutions: &BTreeMap<String, InstitutionAggregateBuilder>,
) -> Vec<InstitutionalAggregate> {
    let mut items = institutions
        .iter()
        .map(|(institution_slug, aggregate)| InstitutionalAggregate {
            institution_slug: institution_slug.clone(),
            repository_count: aggregate.repository_count,
            package_count: aggregate.package_count,
            owner_aliases: aggregate.owner_aliases.iter().cloned().collect(),
            homepage_domains: sorted_domain_counts(&aggregate.homepage_domains),
            security_contact_domains: sorted_domain_counts(&aggregate.security_contact_domains),
            maintenance_status_counts: sorted_status_counts(&aggregate.maintenance_status_counts),
            repository_slug_samples: aggregate
                .repository_slug_samples
                .iter()
                .take(20)
                .cloned()
                .collect(),
        })
        .collect::<Vec<_>>();

    items.sort_by(|left, right| {
        right
            .repository_count
            .cmp(&left.repository_count)
            .then_with(|| right.package_count.cmp(&left.package_count))
            .then_with(|| left.institution_slug.cmp(&right.institution_slug))
    });

    items
}

fn sorted_domain_counts(counts: &BTreeMap<String, usize>) -> Vec<InstitutionDomainCount> {
    let mut items = counts
        .iter()
        .map(|(domain, repository_count)| InstitutionDomainCount {
            domain: domain.clone(),
            repository_count: *repository_count,
        })
        .collect::<Vec<_>>();

    items.sort_by(|left, right| {
        right
            .repository_count
            .cmp(&left.repository_count)
            .then_with(|| left.domain.cmp(&right.domain))
    });

    items
}

fn sorted_status_counts(counts: &BTreeMap<String, usize>) -> Vec<InstitutionStatusCount> {
    let mut items = counts
        .iter()
        .map(|(status, repository_count)| InstitutionStatusCount {
            status: status.clone(),
            repository_count: *repository_count,
        })
        .collect::<Vec<_>>();

    items.sort_by(|left, right| {
        right
            .repository_count
            .cmp(&left.repository_count)
            .then_with(|| left.status.cmp(&right.status))
    });

    items
}

fn write_institutional_home_record(
    output_dir: &Path,
    record: &InstitutionalHomeRecord,
    overwrite: bool,
) -> Result<bool> {
    let output_path = institutional_home_output_path(output_dir, &record.requested_repo_slug);
    if output_path.exists() && !overwrite {
        return Ok(false);
    }

    write_json_atomic(&output_path, record)?;
    Ok(true)
}

fn institutional_home_output_path(output_dir: &Path, repo_slug: &str) -> PathBuf {
    let (owner, repo) = repo_slug
        .split_once('/')
        .unwrap_or(("unknown-owner", repo_slug));
    output_dir.join(owner).join(format!("{repo}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    #[test]
    fn infers_resolved_owner_and_redirect_alias() {
        let repo = GithubRepositoryInspectionInputRecord {
            requested_repo_slug: "01org/cmrt".to_owned(),
            requested_repo_url: "https://github.com/01org/cmrt".to_owned(),
            package_count: 2,
            package_refs: vec![
                InstitutionalPackageRef {
                    input_name: "debian-bookworm".to_owned(),
                    package_id: "libcmrt-dev@1".to_owned(),
                },
                InstitutionalPackageRef {
                    input_name: "debian-bookworm".to_owned(),
                    package_id: "libcmrt1@1".to_owned(),
                },
            ],
            maintenance_assessment: GithubMaintenanceAssessmentInput {
                status: "archived".to_owned(),
            },
            repo_metadata: Some(GithubRepositoryMetadataInput {
                resolved_repo_slug: "intel/cmrt".to_owned(),
                resolved_repo_url: "https://github.com/intel/cmrt".to_owned(),
                homepage_url: Some("https://www.intel.com/products/cmrt".to_owned()),
            }),
            security_signals: GithubRepositorySecuritySignalsInput {
                security_contact_emails: vec!["security@intel.com".to_owned()],
            },
        };

        let record = infer_institutional_home(&repo);
        assert_eq!(record.institution_inference.institution_slug, "intel");
        assert_eq!(record.institution_inference.requested_owner, "01org");
        assert_eq!(
            record.institution_inference.resolved_owner,
            Some("intel".to_owned())
        );
        assert!(record.institution_inference.owner_redirected);
        assert_eq!(record.institution_inference.owner_aliases, vec!["01org"]);
        assert_eq!(
            record.institution_inference.homepage_domains,
            vec!["intel.com".to_owned()]
        );
        assert_eq!(
            record.institution_inference.security_contact_domains,
            vec!["intel.com".to_owned()]
        );
    }

    #[test]
    fn falls_back_to_requested_owner_when_repo_has_no_resolution() {
        let repo = GithubRepositoryInspectionInputRecord {
            requested_repo_slug: "Solo/example".to_owned(),
            requested_repo_url: "https://github.com/Solo/example".to_owned(),
            package_count: 1,
            package_refs: vec![InstitutionalPackageRef {
                input_name: "debian-bookworm".to_owned(),
                package_id: "example@1".to_owned(),
            }],
            maintenance_assessment: GithubMaintenanceAssessmentInput {
                status: "missing".to_owned(),
            },
            repo_metadata: None,
            security_signals: GithubRepositorySecuritySignalsInput::default(),
        };

        let record = infer_institutional_home(&repo);
        assert_eq!(record.institution_inference.institution_slug, "solo");
        assert_eq!(record.institution_inference.requested_owner, "solo");
        assert_eq!(
            record.institution_inference.owner_source,
            "requested_repo_owner"
        );
        assert!(!record.institution_inference.owner_redirected);
    }

    #[test]
    fn aggregates_multiple_repositories_under_one_institution() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("input");
        fs::create_dir_all(input_dir.join("01org")).unwrap();
        fs::write(
            input_dir.join("01org/cmrt.json"),
            r#"
{
  "requested_repo_slug": "01org/cmrt",
  "requested_repo_url": "https://github.com/01org/cmrt",
  "package_count": 2,
  "package_refs": [
    { "input_name": "debian-bookworm", "package_id": "libcmrt-dev@1" },
    { "input_name": "debian-bookworm", "package_id": "libcmrt1@1" }
  ],
  "maintenance_assessment": { "status": "archived" },
  "repo_metadata": {
    "resolved_repo_slug": "intel/cmrt",
    "resolved_repo_url": "https://github.com/intel/cmrt",
    "homepage_url": "https://www.intel.com/cmrt"
  },
  "security_signals": {
    "security_contact_emails": ["security@intel.com"]
  }
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("01org/intel-cmt-cat.json"),
            r#"
{
  "requested_repo_slug": "01org/intel-cmt-cat",
  "requested_repo_url": "https://github.com/01org/intel-cmt-cat",
  "package_count": 1,
  "package_refs": [
    { "input_name": "debian-bookworm", "package_id": "intel-cmt-cat@1" }
  ],
  "maintenance_assessment": { "status": "active" },
  "repo_metadata": {
    "resolved_repo_slug": "intel/intel-cmt-cat",
    "resolved_repo_url": "https://github.com/intel/intel-cmt-cat",
    "homepage_url": "https://www.intel.com/cmt-cat"
  },
  "security_signals": {
    "security_contact_emails": ["product-security@intel.com"]
  }
}
"#,
        )
        .unwrap();

        let output_dir = temp_dir.path().join("output");
        run(&input_dir, &output_dir, true).unwrap();

        let institutions_path = output_dir.join("institutions.json");
        let file = File::open(&institutions_path).unwrap();
        let index: InstitutionalHomeIndex = serde_json::from_reader(BufReader::new(file)).unwrap();

        assert_eq!(index.institution_count, 1);
        assert_eq!(index.institutions[0].institution_slug, "intel");
        assert_eq!(index.institutions[0].repository_count, 2);
        assert_eq!(index.institutions[0].package_count, 3);
        assert_eq!(index.institutions[0].owner_aliases, vec!["01org"]);
        assert_eq!(
            index.institutions[0].homepage_domains,
            vec![InstitutionDomainCount {
                domain: "intel.com".to_owned(),
                repository_count: 2,
            }]
        );
    }
}
