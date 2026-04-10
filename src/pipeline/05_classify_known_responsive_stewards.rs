use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::pipeline::common::{write_input_scoped_json, write_json_atomic};
use crate::pipeline::schema::{GithubUrlKind, NormalizedGithubHomepageRecord};

/// Classify GitHub package links against a checked-in responsive-steward registry.
pub(crate) fn run(
    input_dir: &Path,
    registry_path: &Path,
    output_dir: &Path,
    overwrite: bool,
) -> Result<()> {
    let registry = load_known_responsive_steward_registry(registry_path)?;
    let owner_lookup = build_owner_lookup(&registry)?;
    let applied_assumption_ids = registry
        .assumptions
        .iter()
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();
    let mut total_github_package_records = 0usize;
    let mut canonical_repo_records = 0usize;
    let mut fast_path_package_records = 0usize;
    let mut matched_primary_owner_records = 0usize;
    let mut matched_alias_owner_records = 0usize;
    let mut written_records = 0usize;
    let mut skipped_records = 0usize;
    let mut fast_path_canonical_repositories = BTreeSet::new();
    let mut needs_github_resolution_canonical_repositories = BTreeSet::new();
    let mut responsive_steward_aggregates =
        BTreeMap::<String, KnownInstitutionAggregateBuilder>::new();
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
        let mut input_canonical_repo_records = 0usize;
        let mut input_fast_path_records = 0usize;
        let mut input_written_records = 0usize;
        let mut input_skipped_records = 0usize;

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
                    "failed to open normalized GitHub homepage record {}",
                    package_path.display()
                )
            })?;
            let record: NormalizedGithubHomepageRecord =
                serde_json::from_reader(BufReader::new(file)).with_context(|| {
                    format!(
                        "failed to parse normalized GitHub homepage record {}",
                        package_path.display()
                    )
                })?;

            total_github_package_records += 1;
            input_total += 1;

            if record.canonical_repo_slug.is_some() {
                canonical_repo_records += 1;
                input_canonical_repo_records += 1;
            }

            let output_record =
                classify_known_responsive_steward(&record, &owner_lookup, &applied_assumption_ids);
            if let Some(repo_slug) = output_record.canonical_repo_slug.as_ref() {
                match output_record.analysis_lane {
                    InstitutionAnalysisLane::FastPathSkip => {
                        fast_path_canonical_repositories.insert(repo_slug.clone());
                    }
                    InstitutionAnalysisLane::NeedsGithubResolution => {
                        needs_github_resolution_canonical_repositories.insert(repo_slug.clone());
                    }
                }
            }

            if output_record.analysis_lane == InstitutionAnalysisLane::FastPathSkip {
                fast_path_package_records += 1;
                input_fast_path_records += 1;
                if let Some(known_responsive_steward) =
                    output_record.known_responsive_steward.as_ref()
                {
                    if known_responsive_steward.matched_owner_is_alias {
                        matched_alias_owner_records += 1;
                    } else {
                        matched_primary_owner_records += 1;
                    }
                    aggregate_known_responsive_steward(
                        &mut responsive_steward_aggregates,
                        &output_record,
                    );
                }
            }

            if write_input_scoped_json(
                output_dir,
                &record.input_name,
                &record.package_id,
                &output_record,
                overwrite,
            )? {
                written_records += 1;
                input_written_records += 1;
            } else {
                skipped_records += 1;
                input_skipped_records += 1;
            }
        }

        input_summaries.push(InputKnownInstitutionSummary {
            input_name,
            total_github_package_records: input_total,
            canonical_repo_records: input_canonical_repo_records,
            fast_path_package_records: input_fast_path_records,
            needs_github_resolution_package_records: input_total - input_fast_path_records,
            written_records: input_written_records,
            skipped_records: input_skipped_records,
        });
    }

    input_summaries.sort_by(|left, right| left.input_name.cmp(&right.input_name));
    let responsive_stewards = sorted_known_institution_aggregates(&responsive_steward_aggregates);
    let responsive_steward_index = KnownInstitutionIndex {
        analyzed_input_dir: input_dir.display().to_string(),
        registry_path: registry_path.display().to_string(),
        output_dir: output_dir.display().to_string(),
        registry_version: registry.registry_version,
        applied_assumption_ids: applied_assumption_ids.clone(),
        responsive_steward_count: responsive_stewards.len(),
        responsive_stewards,
    };
    let summary = KnownInstitutionClassificationSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        registry_path: registry_path.display().to_string(),
        output_dir: output_dir.display().to_string(),
        registry_version: registry.registry_version,
        applied_assumption_ids,
        known_responsive_steward_count: registry.institutions.len(),
        total_github_package_records,
        canonical_repo_records,
        fast_path_package_records,
        fast_path_canonical_repositories: fast_path_canonical_repositories.len(),
        needs_github_resolution_package_records: total_github_package_records
            - fast_path_package_records,
        needs_github_resolution_canonical_repositories:
            needs_github_resolution_canonical_repositories.len(),
        distinct_fast_path_responsive_stewards: responsive_steward_index.responsive_steward_count,
        matched_primary_owner_records,
        matched_alias_owner_records,
        written_records,
        skipped_records,
        top_responsive_stewards: responsive_steward_index
            .responsive_stewards
            .iter()
            .take(50)
            .map(|item| TopKnownInstitutionSummary {
                responsive_steward_slug: item.responsive_steward_slug.clone(),
                display_name: item.display_name.clone(),
                package_count: item.package_count,
                canonical_repo_count: item.canonical_repo_count,
            })
            .collect(),
        input_summaries,
    };

    write_json_atomic(
        &output_dir.join("responsive-stewards.json"),
        &responsive_steward_index,
    )?;
    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "total_github_package_records={} canonical_repo_records={} fast_path_package_records={} fast_path_canonical_repositories={} needs_github_resolution_package_records={} needs_github_resolution_canonical_repositories={} distinct_fast_path_responsive_stewards={} written_records={} skipped_records={} output_dir={}",
        summary.total_github_package_records,
        summary.canonical_repo_records,
        summary.fast_path_package_records,
        summary.fast_path_canonical_repositories,
        summary.needs_github_resolution_package_records,
        summary.needs_github_resolution_canonical_repositories,
        summary.distinct_fast_path_responsive_stewards,
        summary.written_records,
        summary.skipped_records,
        output_dir.display()
    );

    for item in summary.top_responsive_stewards.iter().take(10) {
        println!(
            "top_responsive_steward responsive_steward_slug={} package_count={} canonical_repo_count={}",
            item.responsive_steward_slug, item.package_count, item.canonical_repo_count
        );
    }

    Ok(())
}

#[derive(Debug, Deserialize)]
struct KnownInstitutionRegistry {
    registry_version: usize,
    assumptions: Vec<KnownInstitutionAssumption>,
    #[serde(rename = "responsive_stewards")]
    institutions: Vec<KnownInstitutionEntry>,
}

#[derive(Debug, Deserialize)]
struct KnownInstitutionAssumption {
    id: String,
    statement: String,
    scope: String,
    risk: String,
}

#[derive(Debug, Clone, Deserialize)]
struct KnownInstitutionEntry {
    #[serde(rename = "responsive_steward_slug")]
    institution_slug: String,
    display_name: String,
    kind: String,
    primary_github_owner: String,
    #[serde(default)]
    github_owner_aliases: Vec<String>,
    #[serde(default)]
    domains: Vec<String>,
}

#[derive(Debug, Clone)]
struct KnownInstitutionOwnerLookupEntry {
    responsive_steward_slug: String,
    display_name: String,
    kind: String,
    primary_github_owner: String,
    matched_github_owner: String,
    matched_owner_is_alias: bool,
    domains: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum InstitutionAnalysisLane {
    FastPathSkip,
    NeedsGithubResolution,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct KnownInstitutionClassificationRecord {
    package_id: String,
    input_name: String,
    homepage: String,
    normalized_github_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    canonical_repo_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    canonical_repo_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested_owner: Option<String>,
    url_kind: GithubUrlKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
    analysis_lane: InstitutionAnalysisLane,
    reason_codes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    known_responsive_steward: Option<KnownInstitutionMatch>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct KnownInstitutionMatch {
    responsive_steward_slug: String,
    display_name: String,
    kind: String,
    primary_github_owner: String,
    matched_github_owner: String,
    matched_owner_is_alias: bool,
    domains: Vec<String>,
    assumptions_applied: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct KnownInstitutionIndex {
    analyzed_input_dir: String,
    registry_path: String,
    output_dir: String,
    registry_version: usize,
    applied_assumption_ids: Vec<String>,
    responsive_steward_count: usize,
    responsive_stewards: Vec<KnownInstitutionAggregate>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct KnownInstitutionClassificationSummary {
    analyzed_input_dir: String,
    registry_path: String,
    output_dir: String,
    registry_version: usize,
    applied_assumption_ids: Vec<String>,
    known_responsive_steward_count: usize,
    total_github_package_records: usize,
    canonical_repo_records: usize,
    fast_path_package_records: usize,
    fast_path_canonical_repositories: usize,
    needs_github_resolution_package_records: usize,
    needs_github_resolution_canonical_repositories: usize,
    distinct_fast_path_responsive_stewards: usize,
    matched_primary_owner_records: usize,
    matched_alias_owner_records: usize,
    written_records: usize,
    skipped_records: usize,
    top_responsive_stewards: Vec<TopKnownInstitutionSummary>,
    input_summaries: Vec<InputKnownInstitutionSummary>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct TopKnownInstitutionSummary {
    responsive_steward_slug: String,
    display_name: String,
    package_count: usize,
    canonical_repo_count: usize,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct InputKnownInstitutionSummary {
    input_name: String,
    total_github_package_records: usize,
    canonical_repo_records: usize,
    fast_path_package_records: usize,
    needs_github_resolution_package_records: usize,
    written_records: usize,
    skipped_records: usize,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct KnownInstitutionAggregate {
    responsive_steward_slug: String,
    display_name: String,
    kind: String,
    package_count: usize,
    canonical_repo_count: usize,
    matched_github_owners: Vec<String>,
    domains: Vec<String>,
    input_names: Vec<String>,
    canonical_repo_samples: Vec<String>,
}

#[derive(Debug, Default)]
struct KnownInstitutionAggregateBuilder {
    display_name: String,
    kind: String,
    package_count: usize,
    canonical_repositories: BTreeSet<String>,
    matched_github_owners: BTreeSet<String>,
    domains: BTreeSet<String>,
    input_names: BTreeSet<String>,
}

fn load_known_responsive_steward_registry(path: &Path) -> Result<KnownInstitutionRegistry> {
    let file =
        File::open(path).with_context(|| format!("failed to open registry {}", path.display()))?;
    let mut registry: KnownInstitutionRegistry = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("failed to parse registry {}", path.display()))?;

    for assumption in &mut registry.assumptions {
        assumption.id = normalize_registry_token(&assumption.id);
        assumption.statement = assumption.statement.trim().to_owned();
        assumption.scope = assumption.scope.trim().to_owned();
        assumption.risk = assumption.risk.trim().to_owned();
        if assumption.id.is_empty()
            || assumption.statement.is_empty()
            || assumption.scope.is_empty()
            || assumption.risk.is_empty()
        {
            bail!(
                "registry assumption fields must be non-empty in {}",
                path.display()
            );
        }
    }

    let mut seen_assumption_ids = BTreeSet::new();
    for assumption in &registry.assumptions {
        if !seen_assumption_ids.insert(assumption.id.clone()) {
            bail!(
                "duplicate registry assumption id {} in {}",
                assumption.id,
                path.display()
            );
        }
    }

    for institution in &mut registry.institutions {
        institution.institution_slug = normalize_registry_token(&institution.institution_slug);
        institution.display_name = institution.display_name.trim().to_owned();
        institution.kind = normalize_registry_token(&institution.kind);
        institution.primary_github_owner =
            normalize_registry_token(&institution.primary_github_owner);
        institution.github_owner_aliases = institution
            .github_owner_aliases
            .iter()
            .map(|owner| normalize_registry_token(owner))
            .filter(|owner| !owner.is_empty() && owner != &institution.primary_github_owner)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        institution.domains = institution
            .domains
            .iter()
            .filter_map(|domain| normalize_registry_domain(domain))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        if institution.institution_slug.is_empty()
            || institution.display_name.is_empty()
            || institution.kind.is_empty()
            || institution.primary_github_owner.is_empty()
        {
            bail!(
                "registry responsive steward fields must be non-empty in {}",
                path.display()
            );
        }
    }

    Ok(registry)
}

fn build_owner_lookup(
    registry: &KnownInstitutionRegistry,
) -> Result<BTreeMap<String, KnownInstitutionOwnerLookupEntry>> {
    let mut owner_lookup = BTreeMap::new();

    for institution in &registry.institutions {
        insert_known_owner(
            &mut owner_lookup,
            institution,
            &institution.primary_github_owner,
            false,
        )?;
        for alias in &institution.github_owner_aliases {
            insert_known_owner(&mut owner_lookup, institution, alias, true)?;
        }
    }

    Ok(owner_lookup)
}

fn insert_known_owner(
    owner_lookup: &mut BTreeMap<String, KnownInstitutionOwnerLookupEntry>,
    institution: &KnownInstitutionEntry,
    matched_owner: &str,
    matched_owner_is_alias: bool,
) -> Result<()> {
    let key = normalize_registry_token(matched_owner);
    if let Some(existing) = owner_lookup.get(&key) {
        bail!(
            "github owner {} is claimed by both {} and {}",
            key,
            existing.responsive_steward_slug,
            institution.institution_slug
        );
    }

    owner_lookup.insert(
        key.clone(),
        KnownInstitutionOwnerLookupEntry {
            responsive_steward_slug: institution.institution_slug.clone(),
            display_name: institution.display_name.clone(),
            kind: institution.kind.clone(),
            primary_github_owner: institution.primary_github_owner.clone(),
            matched_github_owner: key,
            matched_owner_is_alias,
            domains: institution.domains.clone(),
        },
    );

    Ok(())
}

fn classify_known_responsive_steward(
    record: &NormalizedGithubHomepageRecord,
    owner_lookup: &BTreeMap<String, KnownInstitutionOwnerLookupEntry>,
    applied_assumption_ids: &[String],
) -> KnownInstitutionClassificationRecord {
    let requested_owner = record
        .canonical_repo_slug
        .as_deref()
        .and_then(repo_owner_from_slug);
    let known_responsive_steward = requested_owner
        .as_deref()
        .and_then(|owner| owner_lookup.get(owner));

    let (analysis_lane, reason_codes, known_responsive_steward) =
        match (requested_owner.as_deref(), known_responsive_steward) {
            (_, Some(known_responsive_steward)) => (
                InstitutionAnalysisLane::FastPathSkip,
                vec!["requested_repo_owner_matches_known_responsive_steward_registry".to_owned()],
                Some(KnownInstitutionMatch {
                    responsive_steward_slug: known_responsive_steward
                        .responsive_steward_slug
                        .clone(),
                    display_name: known_responsive_steward.display_name.clone(),
                    kind: known_responsive_steward.kind.clone(),
                    primary_github_owner: known_responsive_steward.primary_github_owner.clone(),
                    matched_github_owner: known_responsive_steward.matched_github_owner.clone(),
                    matched_owner_is_alias: known_responsive_steward.matched_owner_is_alias,
                    domains: known_responsive_steward.domains.clone(),
                    assumptions_applied: applied_assumption_ids.to_vec(),
                }),
            ),
            (Some(_), None) => (
                InstitutionAnalysisLane::NeedsGithubResolution,
                vec!["requested_repo_owner_not_in_known_responsive_steward_registry".to_owned()],
                None,
            ),
            (None, _) => (
                InstitutionAnalysisLane::NeedsGithubResolution,
                vec!["no_canonical_repo_slug".to_owned()],
                None,
            ),
        };

    KnownInstitutionClassificationRecord {
        package_id: record.package_id.clone(),
        input_name: record.input_name.clone(),
        homepage: record.homepage.clone(),
        normalized_github_url: record.normalized_github_url.clone(),
        canonical_repo_url: record.canonical_repo_url.clone(),
        canonical_repo_slug: record.canonical_repo_slug.clone(),
        requested_owner,
        url_kind: record.url_kind,
        stale: record.stale,
        analysis_lane,
        reason_codes,
        known_responsive_steward,
    }
}

fn aggregate_known_responsive_steward(
    institution_aggregates: &mut BTreeMap<String, KnownInstitutionAggregateBuilder>,
    record: &KnownInstitutionClassificationRecord,
) {
    let Some(known_responsive_steward) = record.known_responsive_steward.as_ref() else {
        return;
    };

    let aggregate = institution_aggregates
        .entry(known_responsive_steward.responsive_steward_slug.clone())
        .or_default();
    aggregate.display_name = known_responsive_steward.display_name.clone();
    aggregate.kind = known_responsive_steward.kind.clone();
    aggregate.package_count += 1;
    aggregate
        .matched_github_owners
        .insert(known_responsive_steward.matched_github_owner.clone());
    for domain in &known_responsive_steward.domains {
        aggregate.domains.insert(domain.clone());
    }
    aggregate.input_names.insert(record.input_name.clone());
    if let Some(repo_slug) = record.canonical_repo_slug.as_ref() {
        aggregate.canonical_repositories.insert(repo_slug.clone());
    }
}

fn sorted_known_institution_aggregates(
    institution_aggregates: &BTreeMap<String, KnownInstitutionAggregateBuilder>,
) -> Vec<KnownInstitutionAggregate> {
    let mut items = institution_aggregates
        .iter()
        .map(
            |(responsive_steward_slug, aggregate)| KnownInstitutionAggregate {
                responsive_steward_slug: responsive_steward_slug.clone(),
                display_name: aggregate.display_name.clone(),
                kind: aggregate.kind.clone(),
                package_count: aggregate.package_count,
                canonical_repo_count: aggregate.canonical_repositories.len(),
                matched_github_owners: aggregate.matched_github_owners.iter().cloned().collect(),
                domains: aggregate.domains.iter().cloned().collect(),
                input_names: aggregate.input_names.iter().cloned().collect(),
                canonical_repo_samples: aggregate
                    .canonical_repositories
                    .iter()
                    .take(20)
                    .cloned()
                    .collect(),
            },
        )
        .collect::<Vec<_>>();

    items.sort_by(|left, right| {
        right
            .package_count
            .cmp(&left.package_count)
            .then_with(|| right.canonical_repo_count.cmp(&left.canonical_repo_count))
            .then_with(|| {
                left.responsive_steward_slug
                    .cmp(&right.responsive_steward_slug)
            })
    });

    items
}

fn repo_owner_from_slug(repo_slug: &str) -> Option<String> {
    repo_slug
        .split_once('/')
        .map(|(owner, _)| normalize_registry_token(owner))
}

fn normalize_registry_token(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn normalize_registry_domain(domain: &str) -> Option<String> {
    let normalized = normalize_registry_token(domain);
    if normalized.is_empty() {
        return None;
    }

    Some(
        normalized
            .strip_prefix("www.")
            .unwrap_or(&normalized)
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    #[test]
    fn classifies_known_responsive_steward_alias_as_fast_path() {
        let record = NormalizedGithubHomepageRecord {
            package_id: "intel-cmt-cat@1".to_owned(),
            input_name: "debian-bookworm".to_owned(),
            homepage: "https://github.com/01org/intel-cmt-cat".to_owned(),
            normalized_github_url: "https://github.com/01org/intel-cmt-cat".to_owned(),
            canonical_repo_url: Some("https://github.com/01org/intel-cmt-cat".to_owned()),
            canonical_repo_slug: Some("01org/intel-cmt-cat".to_owned()),
            url_kind: GithubUrlKind::Repo,
            stale: None,
        };
        let registry = KnownInstitutionRegistry {
            registry_version: 1,
            assumptions: vec![KnownInstitutionAssumption {
                id: "known_responsive_steward_owner_not_redirected_to_unknown_owner".to_owned(),
                statement:
                    "assume requested responsive-steward owners do not redirect to unknown owners"
                        .to_owned(),
                scope: "offline_known_responsive_steward_fast_path".to_owned(),
                risk: "false fast path".to_owned(),
            }],
            institutions: vec![KnownInstitutionEntry {
                institution_slug: "intel".to_owned(),
                display_name: "Intel".to_owned(),
                kind: "corporation".to_owned(),
                primary_github_owner: "intel".to_owned(),
                github_owner_aliases: vec!["01org".to_owned()],
                domains: vec!["intel.com".to_owned()],
            }],
        };
        let owner_lookup = build_owner_lookup(&registry).unwrap();
        let assumptions = registry
            .assumptions
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();

        let classification =
            classify_known_responsive_steward(&record, &owner_lookup, &assumptions);
        assert_eq!(
            classification.analysis_lane,
            InstitutionAnalysisLane::FastPathSkip
        );
        assert_eq!(classification.requested_owner, Some("01org".to_owned()));
        assert_eq!(
            classification.known_responsive_steward,
            Some(KnownInstitutionMatch {
                responsive_steward_slug: "intel".to_owned(),
                display_name: "Intel".to_owned(),
                kind: "corporation".to_owned(),
                primary_github_owner: "intel".to_owned(),
                matched_github_owner: "01org".to_owned(),
                matched_owner_is_alias: true,
                domains: vec!["intel.com".to_owned()],
                assumptions_applied: vec![
                    "known_responsive_steward_owner_not_redirected_to_unknown_owner".to_owned()
                ],
            })
        );
    }

    #[test]
    fn leaves_unknown_owner_for_github_resolution() {
        let record = NormalizedGithubHomepageRecord {
            package_id: "proxychains4@1".to_owned(),
            input_name: "debian-bookworm".to_owned(),
            homepage: "https://github.com/rofl0r/proxychains-ng".to_owned(),
            normalized_github_url: "https://github.com/rofl0r/proxychains-ng".to_owned(),
            canonical_repo_url: Some("https://github.com/rofl0r/proxychains-ng".to_owned()),
            canonical_repo_slug: Some("rofl0r/proxychains-ng".to_owned()),
            url_kind: GithubUrlKind::Repo,
            stale: None,
        };

        let classification = classify_known_responsive_steward(&record, &BTreeMap::new(), &[]);
        assert_eq!(
            classification.analysis_lane,
            InstitutionAnalysisLane::NeedsGithubResolution
        );
        assert_eq!(
            classification.reason_codes,
            vec!["requested_repo_owner_not_in_known_responsive_steward_registry"]
        );
        assert_eq!(classification.known_responsive_steward, None);
    }

    #[test]
    fn writes_summary_for_fast_path_and_unmatched_records() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("04-github-homepages");
        fs::create_dir_all(input_dir.join("debian-bookworm")).unwrap();
        let registry_path = temp_dir.path().join("pipeline/responsive-stewards.json");
        fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
        fs::write(
            &registry_path,
            r#"
{
  "registry_version": 1,
  "assumptions": [
    {
      "id": "known_responsive_steward_owner_not_redirected_to_unknown_owner",
      "statement": "assume requested responsive-steward owners do not redirect to unknown owners",
      "scope": "offline_known_responsive_steward_fast_path",
      "risk": "false fast path if a repo moved away from a known responsive steward"
    }
  ],
  "responsive_stewards": [
    {
      "responsive_steward_slug": "intel",
      "display_name": "Intel",
      "kind": "corporation",
      "primary_github_owner": "intel",
      "github_owner_aliases": ["01org"],
      "domains": ["intel.com"]
    }
  ]
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("debian-bookworm/intel-cmt-cat@1.json"),
            serde_json::to_string_pretty(&NormalizedGithubHomepageRecord {
                package_id: "intel-cmt-cat@1".to_owned(),
                input_name: "debian-bookworm".to_owned(),
                homepage: "https://github.com/01org/intel-cmt-cat".to_owned(),
                normalized_github_url: "https://github.com/01org/intel-cmt-cat".to_owned(),
                canonical_repo_url: Some("https://github.com/01org/intel-cmt-cat".to_owned()),
                canonical_repo_slug: Some("01org/intel-cmt-cat".to_owned()),
                url_kind: GithubUrlKind::Repo,
                stale: None,
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            input_dir.join("debian-bookworm/proxychains4@1.json"),
            serde_json::to_string_pretty(&NormalizedGithubHomepageRecord {
                package_id: "proxychains4@1".to_owned(),
                input_name: "debian-bookworm".to_owned(),
                homepage: "https://github.com/rofl0r/proxychains-ng".to_owned(),
                normalized_github_url: "https://github.com/rofl0r/proxychains-ng".to_owned(),
                canonical_repo_url: Some("https://github.com/rofl0r/proxychains-ng".to_owned()),
                canonical_repo_slug: Some("rofl0r/proxychains-ng".to_owned()),
                url_kind: GithubUrlKind::Repo,
                stale: None,
            })
            .unwrap(),
        )
        .unwrap();

        let output_dir = temp_dir.path().join("05-known-responsive-stewards");
        run(&input_dir, &registry_path, &output_dir, true).unwrap();

        let summary_path = output_dir.join("summary.json");
        let file = File::open(&summary_path).unwrap();
        let summary: KnownInstitutionClassificationSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.total_github_package_records, 2);
        assert_eq!(summary.fast_path_package_records, 1);
        assert_eq!(summary.needs_github_resolution_package_records, 1);
        assert_eq!(summary.distinct_fast_path_responsive_stewards, 1);

        let output_record_path = output_dir.join("debian-bookworm/intel-cmt-cat@1.json");
        let file = File::open(output_record_path).unwrap();
        let record: KnownInstitutionClassificationRecord =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(record.analysis_lane, InstitutionAnalysisLane::FastPathSkip);
        assert_eq!(
            record
                .known_responsive_steward
                .as_ref()
                .unwrap()
                .responsive_steward_slug,
            "intel"
        );
    }
}
