use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::pipeline::common::{temp_path_for, write_json_atomic};

const CODEX_OUTPUT_SCHEMA_FILE_NAME: &str = "codex-output-schema.json";
const OWNER_SAMPLE_LIMIT: usize = 20;
const BATCH_OWNER_SIGNAL_SAMPLE_LIMIT: usize = 3;

/// Ask the Codex CLI to classify unresolved GitHub owners as responsive stewards in batches.
pub(crate) fn run(
    input_dir: &Path,
    registry_path: &Path,
    output_dir: &Path,
    max_owners: Option<usize>,
    batch_size: usize,
    codex_bin: &Path,
    codex_model: &str,
    codex_reasoning_effort: &str,
    write_evidence_only: bool,
    overwrite: bool,
) -> Result<()> {
    let owner_limit = max_owners.context(
        "refusing to analyze all unresolved owners without --max-owners; pass an explicit limit",
    )?;
    if batch_size == 0 {
        bail!("batch_size must be at least 1");
    }

    let registry = load_known_responsive_steward_registry_snapshot(registry_path)?;
    let unresolved_owners = load_unresolved_owner_candidates(input_dir)?;
    let total_unresolved_package_records = unresolved_owners
        .iter()
        .map(|owner| owner.package_count)
        .sum();
    let total_unresolved_owners = unresolved_owners.len();
    let selected_owners = unresolved_owners
        .into_iter()
        .take(owner_limit)
        .collect::<Vec<_>>();
    let selected_unresolved_package_records = selected_owners
        .iter()
        .map(|owner| owner.package_count)
        .sum();

    if !write_evidence_only {
        ensure_codex_available(codex_bin)?;
    }

    let schema_path = output_dir.join(CODEX_OUTPUT_SCHEMA_FILE_NAME);
    write_json_atomic(&schema_path, &codex_output_schema())?;
    let workspace_root =
        std::env::current_dir().context("failed to resolve current working directory")?;
    let registry_abs_path = absolute_path(registry_path, &workspace_root);
    let schema_abs_path = absolute_path(&schema_path, &workspace_root);
    let batch_plans = selected_owners
        .chunks(batch_size)
        .enumerate()
        .map(|(batch_index, owners)| BatchPlan {
            batch_id: format!("batch-{batch_number:04}", batch_number = batch_index + 1),
            owners: owners.to_vec(),
        })
        .collect::<Vec<_>>();
    let selected_batches = batch_plans.len();

    let mut completed_records = 0usize;
    let mut evidence_only_records = 0usize;
    let mut error_records = 0usize;
    let mut likely_responsive_steward_records = 0usize;
    let mut unclear_steward_records = 0usize;
    let mut unlikely_responsive_steward_records = 0usize;
    let mut suggested_add_new_responsive_steward_records = 0usize;
    let mut suggested_add_alias_records = 0usize;
    let mut completed_batches = 0usize;
    let mut evidence_only_batches = 0usize;
    let mut error_batches = 0usize;
    let mut reused_batches = 0usize;
    let mut reused_records = 0usize;
    let mut batched_owners = 0usize;
    let mut batched_unresolved_package_records = 0usize;
    let mut written_records = 0usize;
    let mut skipped_records = 0usize;
    let mut written_batch_artifacts = 0usize;
    let mut batch_summaries = Vec::new();

    for batch_plan in &batch_plans {
        let batch_id = batch_plan.batch_id.clone();
        let owner_batch = batch_plan.owners.as_slice();
        let evidence_path = responsive_steward_batch_evidence_path(output_dir, &batch_id);
        let prompt_path = responsive_steward_batch_prompt_path(output_dir, &batch_id);
        let result_path = responsive_steward_batch_result_path(output_dir, &batch_id);
        let stdout_path = responsive_steward_batch_stdout_path(output_dir, &batch_id);
        let stderr_path = responsive_steward_batch_stderr_path(output_dir, &batch_id);
        let completion_path = responsive_steward_batch_completion_path(output_dir, &batch_id);

        if !overwrite {
            if let Some(existing_batch) =
                load_reusable_batch(output_dir, &batch_id, owner_batch, write_evidence_only)?
            {
                if existing_batch.marker_written {
                    written_batch_artifacts += 1;
                }
                reused_batches += 1;
                reused_records += owner_batch.len();
                match existing_batch.status {
                    CodexInstitutionBatchStatus::Completed => {
                        completed_batches += 1;
                    }
                    CodexInstitutionBatchStatus::EvidenceOnly => {
                        evidence_only_batches += 1;
                    }
                    CodexInstitutionBatchStatus::Error => {
                        error_batches += 1;
                    }
                }

                let record_counts = write_batch_owner_records(
                    output_dir,
                    owner_batch,
                    registry_path,
                    codex_model,
                    codex_reasoning_effort,
                    &batch_id,
                    &evidence_path,
                    &prompt_path,
                    &completion_path,
                    existing_batch.result_path.as_deref(),
                    existing_batch.stdout_path.as_deref(),
                    existing_batch.stderr_path.as_deref(),
                    existing_batch.elapsed_ms,
                    existing_batch.status,
                    existing_batch.inferences.as_ref(),
                    existing_batch.error.as_deref(),
                    false,
                )?;
                completed_records += record_counts.completed_records;
                evidence_only_records += record_counts.evidence_only_records;
                error_records += record_counts.error_records;
                likely_responsive_steward_records +=
                    record_counts.likely_responsive_steward_records;
                unclear_steward_records += record_counts.unclear_steward_records;
                unlikely_responsive_steward_records +=
                    record_counts.unlikely_responsive_steward_records;
                suggested_add_new_responsive_steward_records +=
                    record_counts.suggested_add_new_responsive_steward_records;
                suggested_add_alias_records += record_counts.suggested_add_alias_records;
                written_records += record_counts.written_records;
                skipped_records += record_counts.skipped_records;

                batch_summaries.push(CodexInstitutionBatchSummary {
                    batch_id,
                    owner_count: owner_batch.len(),
                    elapsed_ms: existing_batch.elapsed_ms,
                    status: existing_batch.status,
                    reused: true,
                    evidence_path: evidence_path.display().to_string(),
                    prompt_path: prompt_path.display().to_string(),
                    completion_path: completion_path.display().to_string(),
                    result_path: existing_batch.result_path,
                    stdout_path: existing_batch.stdout_path,
                    stderr_path: existing_batch.stderr_path,
                    error: existing_batch.error,
                });
                continue;
            }
        }

        batched_owners += owner_batch.len();
        batched_unresolved_package_records += owner_batch
            .iter()
            .map(|owner| owner.package_count)
            .sum::<usize>();

        let batch_evidence = CodexInstitutionBatchEvidence {
            batch_id: batch_id.clone(),
            owner_count: owner_batch.len(),
            owners: owner_batch
                .iter()
                .map(CodexInstitutionBatchOwnerEvidence::from)
                .collect(),
        };
        write_json_atomic(&evidence_path, &batch_evidence)?;
        written_batch_artifacts += 1;

        let evidence_abs_path = absolute_path(&evidence_path, &workspace_root);
        let prompt = build_codex_prompt(&evidence_abs_path, &registry_abs_path, owner_batch.len());
        write_text_atomic(&prompt_path, &prompt)?;
        written_batch_artifacts += 1;

        let batch_started_at = Instant::now();
        let (
            batch_inferences,
            batch_error,
            batch_status,
            batch_result_path,
            batch_stdout_path,
            batch_stderr_path,
        ) = if write_evidence_only {
            evidence_only_batches += 1;
            (
                None,
                None,
                CodexInstitutionBatchStatus::EvidenceOnly,
                None,
                None,
                None,
            )
        } else {
            match run_codex_responsive_steward_analysis(
                codex_bin,
                codex_model,
                codex_reasoning_effort,
                &workspace_root,
                &schema_abs_path,
                &prompt,
                &result_path,
                &stdout_path,
                &stderr_path,
                owner_batch,
            ) {
                Ok(inferences) => {
                    completed_batches += 1;
                    written_batch_artifacts += 3;
                    (
                        Some(inferences),
                        None,
                        CodexInstitutionBatchStatus::Completed,
                        Some(result_path.display().to_string()),
                        Some(stdout_path.display().to_string()),
                        Some(stderr_path.display().to_string()),
                    )
                }
                Err(error) => {
                    error_batches += 1;
                    let batch_result_path = result_path
                        .exists()
                        .then(|| result_path.display().to_string());
                    let batch_stdout_path = stdout_path
                        .exists()
                        .then(|| stdout_path.display().to_string());
                    let batch_stderr_path = stderr_path
                        .exists()
                        .then(|| stderr_path.display().to_string());
                    (
                        None,
                        Some(error.to_string()),
                        CodexInstitutionBatchStatus::Error,
                        batch_result_path,
                        batch_stdout_path,
                        batch_stderr_path,
                    )
                }
            }
        };
        let batch_elapsed_ms = batch_started_at.elapsed().as_millis() as u64;

        if batch_status != CodexInstitutionBatchStatus::Error {
            write_batch_completion_marker(
                &completion_path,
                &batch_id,
                owner_batch,
                batch_status,
                batch_elapsed_ms,
                &evidence_path,
                &prompt_path,
                batch_result_path.as_deref(),
                batch_stdout_path.as_deref(),
                batch_stderr_path.as_deref(),
            )?;
            written_batch_artifacts += 1;
        }

        let record_counts = write_batch_owner_records(
            output_dir,
            owner_batch,
            registry_path,
            codex_model,
            codex_reasoning_effort,
            &batch_id,
            &evidence_path,
            &prompt_path,
            &completion_path,
            batch_result_path.as_deref(),
            batch_stdout_path.as_deref(),
            batch_stderr_path.as_deref(),
            batch_elapsed_ms,
            batch_status,
            batch_inferences.as_ref(),
            batch_error.as_deref(),
            overwrite,
        )?;
        completed_records += record_counts.completed_records;
        evidence_only_records += record_counts.evidence_only_records;
        error_records += record_counts.error_records;
        likely_responsive_steward_records += record_counts.likely_responsive_steward_records;
        unclear_steward_records += record_counts.unclear_steward_records;
        unlikely_responsive_steward_records += record_counts.unlikely_responsive_steward_records;
        suggested_add_new_responsive_steward_records +=
            record_counts.suggested_add_new_responsive_steward_records;
        suggested_add_alias_records += record_counts.suggested_add_alias_records;
        written_records += record_counts.written_records;
        skipped_records += record_counts.skipped_records;

        batch_summaries.push(CodexInstitutionBatchSummary {
            batch_id: batch_id.clone(),
            owner_count: owner_batch.len(),
            elapsed_ms: batch_elapsed_ms,
            status: batch_status,
            reused: false,
            evidence_path: evidence_path.display().to_string(),
            prompt_path: prompt_path.display().to_string(),
            completion_path: completion_path.display().to_string(),
            result_path: batch_result_path.clone(),
            stdout_path: batch_stdout_path.clone(),
            stderr_path: batch_stderr_path.clone(),
            error: batch_error.clone(),
        });
    }

    let summary = CodexInstitutionCandidateSummary {
        analyzed_input_dir: input_dir.display().to_string(),
        registry_path: registry_path.display().to_string(),
        output_dir: output_dir.display().to_string(),
        codex_bin: codex_bin.display().to_string(),
        codex_model: codex_model.to_owned(),
        codex_reasoning_effort: codex_reasoning_effort.to_owned(),
        write_evidence_only,
        batch_size,
        total_unresolved_owners,
        total_unresolved_package_records,
        selected_owners: owner_limit.min(total_unresolved_owners),
        selected_unresolved_package_records,
        batched_owners,
        batched_unresolved_package_records,
        selected_batches,
        completed_batches,
        evidence_only_batches,
        error_batches,
        reused_batches,
        reused_records,
        completed_records,
        evidence_only_records,
        error_records,
        likely_responsive_steward_records,
        unclear_steward_records,
        unlikely_responsive_steward_records,
        suggested_add_new_responsive_steward_records,
        suggested_add_alias_records,
        known_registry_responsive_stewards: registry.responsive_stewards.len(),
        written_records,
        skipped_records,
        written_batch_artifacts,
        batch_summaries,
        top_selected_owners: selected_owners
            .iter()
            .take(50)
            .map(|owner| TopUnresolvedOwnerSummary {
                requested_owner: owner.requested_owner.clone(),
                package_count: owner.package_count,
                canonical_repo_count: owner.canonical_repo_count,
            })
            .collect(),
    };

    write_json_atomic(&output_dir.join("summary.json"), &summary)?;

    println!(
        "total_unresolved_owners={} total_unresolved_package_records={} selected_owners={} selected_unresolved_package_records={} batched_owners={} batched_unresolved_package_records={} selected_batches={} completed_batches={} evidence_only_batches={} error_batches={} reused_batches={} reused_records={} completed_records={} evidence_only_records={} error_records={} likely_responsive_steward_records={} unclear_steward_records={} unlikely_responsive_steward_records={} suggested_add_new_responsive_steward_records={} suggested_add_alias_records={} written_records={} skipped_records={} written_batch_artifacts={} output_dir={}",
        summary.total_unresolved_owners,
        summary.total_unresolved_package_records,
        summary.selected_owners,
        summary.selected_unresolved_package_records,
        summary.batched_owners,
        summary.batched_unresolved_package_records,
        summary.selected_batches,
        summary.completed_batches,
        summary.evidence_only_batches,
        summary.error_batches,
        summary.reused_batches,
        summary.reused_records,
        summary.completed_records,
        summary.evidence_only_records,
        summary.error_records,
        summary.likely_responsive_steward_records,
        summary.unclear_steward_records,
        summary.unlikely_responsive_steward_records,
        summary.suggested_add_new_responsive_steward_records,
        summary.suggested_add_alias_records,
        summary.written_records,
        summary.skipped_records,
        summary.written_batch_artifacts,
        output_dir.display()
    );

    for owner in summary.top_selected_owners.iter().take(10) {
        println!(
            "selected_owner requested_owner={} package_count={} canonical_repo_count={}",
            owner.requested_owner, owner.package_count, owner.canonical_repo_count
        );
    }
    for batch in summary.batch_summaries.iter().take(10) {
        println!(
            "batch_summary batch_id={} owner_count={} status={:?} reused={} elapsed_ms={}",
            batch.batch_id, batch.owner_count, batch.status, batch.reused, batch.elapsed_ms
        );
    }

    Ok(())
}

#[derive(Debug, Deserialize)]
struct KnownInstitutionRegistrySnapshot {
    #[serde(rename = "responsive_stewards")]
    responsive_stewards: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct KnownInstitutionClassificationInputRecord {
    package_id: String,
    input_name: String,
    homepage: String,
    #[serde(default)]
    canonical_repo_slug: Option<String>,
    #[serde(default)]
    requested_owner: Option<String>,
    analysis_lane: InstitutionAnalysisLane,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum InstitutionAnalysisLane {
    FastPathSkip,
    NeedsGithubResolution,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct UnresolvedOwnerCandidate {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
    sample_package_ids: Vec<String>,
    sample_input_names: Vec<String>,
    sample_homepages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchEvidence {
    batch_id: String,
    owner_count: usize,
    owners: Vec<CodexInstitutionBatchOwnerEvidence>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchOwnerEvidence {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
}

impl From<&UnresolvedOwnerCandidate> for CodexInstitutionBatchOwnerEvidence {
    fn from(candidate: &UnresolvedOwnerCandidate) -> Self {
        Self {
            requested_owner: candidate.requested_owner.clone(),
            package_count: candidate.package_count,
            canonical_repo_count: candidate.canonical_repo_count,
            sample_repo_slugs: candidate
                .sample_repo_slugs
                .iter()
                .take(BATCH_OWNER_SIGNAL_SAMPLE_LIMIT)
                .cloned()
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionCandidateRecord {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
    sample_repo_slugs: Vec<String>,
    sample_package_ids: Vec<String>,
    sample_input_names: Vec<String>,
    batch_id: String,
    evidence_path: String,
    prompt_path: String,
    completion_path: String,
    registry_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_path: Option<String>,
    batch_elapsed_ms: u64,
    analysis: CodexInstitutionAnalysis,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum CodexInstitutionBatchStatus {
    EvidenceOnly,
    Completed,
    Error,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionAnalysis {
    status: CodexInstitutionAnalysisStatus,
    codex_model: String,
    codex_reasoning_effort: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    inference: Option<CodexInstitutionInference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum CodexInstitutionAnalysisStatus {
    EvidenceOnly,
    Completed,
    Error,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchInference {
    results: Vec<CodexInstitutionBatchInferenceResult>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchInferenceResult {
    requested_owner: String,
    #[serde(flatten)]
    inference: CodexInstitutionInference,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionInference {
    responsiveness_assessment: ResponsivenessAssessment,
    confidence: InstitutionCandidateConfidence,
    recommended_registry_action: InstitutionRegistryAction,
    responsive_steward_name: String,
    responsive_steward_kind: InstitutionKind,
    suggested_responsive_steward_slug: String,
    suggested_primary_github_owner: String,
    suggested_github_owner_aliases: Vec<String>,
    suggested_domains: Vec<String>,
    existing_registry_responsive_steward_slug: String,
    rationale: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResponsivenessAssessment {
    LikelyResponsive,
    Unclear,
    UnlikelyResponsive,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum InstitutionCandidateConfidence {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum InstitutionRegistryAction {
    AddNewResponsiveSteward,
    AddAliasToExistingResponsiveSteward,
    NoRegistryChange,
    Unclear,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum InstitutionKind {
    Corporation,
    Foundation,
    Government,
    Academic,
    Nonprofit,
    Consortium,
    ProjectOrg,
    CommunityOrg,
    StandardsBody,
    Other,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionCandidateSummary {
    analyzed_input_dir: String,
    registry_path: String,
    output_dir: String,
    codex_bin: String,
    codex_model: String,
    codex_reasoning_effort: String,
    write_evidence_only: bool,
    batch_size: usize,
    total_unresolved_owners: usize,
    total_unresolved_package_records: usize,
    selected_owners: usize,
    selected_unresolved_package_records: usize,
    batched_owners: usize,
    batched_unresolved_package_records: usize,
    selected_batches: usize,
    completed_batches: usize,
    evidence_only_batches: usize,
    error_batches: usize,
    reused_batches: usize,
    reused_records: usize,
    completed_records: usize,
    evidence_only_records: usize,
    error_records: usize,
    likely_responsive_steward_records: usize,
    unclear_steward_records: usize,
    unlikely_responsive_steward_records: usize,
    suggested_add_new_responsive_steward_records: usize,
    suggested_add_alias_records: usize,
    known_registry_responsive_stewards: usize,
    written_records: usize,
    skipped_records: usize,
    written_batch_artifacts: usize,
    batch_summaries: Vec<CodexInstitutionBatchSummary>,
    top_selected_owners: Vec<TopUnresolvedOwnerSummary>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchSummary {
    batch_id: String,
    owner_count: usize,
    elapsed_ms: u64,
    status: CodexInstitutionBatchStatus,
    reused: bool,
    evidence_path: String,
    prompt_path: String,
    completion_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct TopUnresolvedOwnerSummary {
    requested_owner: String,
    package_count: usize,
    canonical_repo_count: usize,
}

#[derive(Debug, Default)]
struct UnresolvedOwnerAggregateBuilder {
    package_count: usize,
    repo_slugs: BTreeSet<String>,
    package_ids: BTreeSet<String>,
    input_names: BTreeSet<String>,
    homepages: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct BatchPlan {
    batch_id: String,
    owners: Vec<UnresolvedOwnerCandidate>,
}

#[derive(Debug)]
struct ReusableBatch {
    status: CodexInstitutionBatchStatus,
    elapsed_ms: u64,
    marker_written: bool,
    result_path: Option<String>,
    stdout_path: Option<String>,
    stderr_path: Option<String>,
    inferences: Option<BTreeMap<String, CodexInstitutionInference>>,
    error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct CodexInstitutionBatchCompletion {
    batch_id: String,
    owner_count: usize,
    requested_owners: Vec<String>,
    elapsed_ms: u64,
    status: CodexInstitutionBatchStatus,
    evidence_path: String,
    prompt_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_path: Option<String>,
}

#[derive(Debug, Default)]
struct BatchRecordWriteCounts {
    completed_records: usize,
    evidence_only_records: usize,
    error_records: usize,
    likely_responsive_steward_records: usize,
    unclear_steward_records: usize,
    unlikely_responsive_steward_records: usize,
    suggested_add_new_responsive_steward_records: usize,
    suggested_add_alias_records: usize,
    written_records: usize,
    skipped_records: usize,
}

fn load_known_responsive_steward_registry_snapshot(
    path: &Path,
) -> Result<KnownInstitutionRegistrySnapshot> {
    let file =
        File::open(path).with_context(|| format!("failed to open registry {}", path.display()))?;
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("failed to parse registry {}", path.display()))
}

fn load_unresolved_owner_candidates(input_dir: &Path) -> Result<Vec<UnresolvedOwnerCandidate>> {
    let mut grouped = BTreeMap::<String, UnresolvedOwnerAggregateBuilder>::new();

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
            if package_path.file_name().and_then(OsStr::to_str) == Some("summary.json") {
                continue;
            }

            let file = File::open(&package_path).with_context(|| {
                format!(
                    "failed to open known-responsive-steward classification record {}",
                    package_path.display()
                )
            })?;
            let record: KnownInstitutionClassificationInputRecord =
                serde_json::from_reader(BufReader::new(file)).with_context(|| {
                    format!(
                        "failed to parse known-responsive-steward classification record {}",
                        package_path.display()
                    )
                })?;
            if record.analysis_lane != InstitutionAnalysisLane::NeedsGithubResolution {
                continue;
            }

            let Some(canonical_repo_slug) = record.canonical_repo_slug.as_ref() else {
                continue;
            };
            let requested_owner = record
                .requested_owner
                .clone()
                .or_else(|| repo_owner_from_slug(canonical_repo_slug))
                .context("expected requested_owner or canonical_repo_slug owner")?;

            let aggregate = grouped.entry(requested_owner.clone()).or_default();
            aggregate.package_count += 1;
            aggregate.repo_slugs.insert(canonical_repo_slug.clone());
            aggregate.package_ids.insert(record.package_id);
            aggregate.input_names.insert(record.input_name);
            aggregate.homepages.insert(record.homepage);
        }
    }

    let mut candidates = grouped
        .into_iter()
        .map(|(requested_owner, aggregate)| UnresolvedOwnerCandidate {
            requested_owner,
            package_count: aggregate.package_count,
            canonical_repo_count: aggregate.repo_slugs.len(),
            sample_repo_slugs: aggregate
                .repo_slugs
                .iter()
                .take(OWNER_SAMPLE_LIMIT)
                .cloned()
                .collect(),
            sample_package_ids: aggregate
                .package_ids
                .iter()
                .take(OWNER_SAMPLE_LIMIT)
                .cloned()
                .collect(),
            sample_input_names: aggregate
                .input_names
                .iter()
                .take(OWNER_SAMPLE_LIMIT)
                .cloned()
                .collect(),
            sample_homepages: aggregate
                .homepages
                .iter()
                .take(OWNER_SAMPLE_LIMIT)
                .cloned()
                .collect(),
        })
        .collect::<Vec<_>>();

    candidates.sort_by(|left, right| {
        right
            .package_count
            .cmp(&left.package_count)
            .then_with(|| right.canonical_repo_count.cmp(&left.canonical_repo_count))
            .then_with(|| left.requested_owner.cmp(&right.requested_owner))
    });

    Ok(candidates)
}

fn load_reusable_batch(
    output_dir: &Path,
    batch_id: &str,
    owner_batch: &[UnresolvedOwnerCandidate],
    write_evidence_only: bool,
) -> Result<Option<ReusableBatch>> {
    let completion_path = responsive_steward_batch_completion_path(output_dir, batch_id);
    if let Some(completion) = load_batch_completion(&completion_path)? {
        if completion_matches_batch(&completion, batch_id, owner_batch)
            && completion_is_reusable_for_run(completion.status, write_evidence_only)
        {
            if completion.status == CodexInstitutionBatchStatus::Completed {
                let Some(result_path) = completion.result_path.as_ref() else {
                    return Ok(None);
                };
                let result_path = PathBuf::from(result_path);
                let inferences =
                    load_codex_batch_inference_from_result_path(&result_path, owner_batch).ok();
                if let Some(inferences) = inferences {
                    return Ok(Some(ReusableBatch {
                        status: completion.status,
                        elapsed_ms: completion.elapsed_ms,
                        marker_written: false,
                        result_path: completion.result_path,
                        stdout_path: completion.stdout_path,
                        stderr_path: completion.stderr_path,
                        inferences: Some(inferences),
                        error: None,
                    }));
                }
            } else {
                return Ok(Some(ReusableBatch {
                    status: completion.status,
                    elapsed_ms: completion.elapsed_ms,
                    marker_written: false,
                    result_path: completion.result_path,
                    stdout_path: completion.stdout_path,
                    stderr_path: completion.stderr_path,
                    inferences: None,
                    error: None,
                }));
            }
        }
    }

    if write_evidence_only {
        return Ok(None);
    }

    let result_path = responsive_steward_batch_result_path(output_dir, batch_id);
    if !result_path.exists() {
        return Ok(None);
    }

    let Ok(inferences) = load_codex_batch_inference_from_result_path(&result_path, owner_batch)
    else {
        return Ok(None);
    };

    let evidence_path = responsive_steward_batch_evidence_path(output_dir, batch_id);
    let prompt_path = responsive_steward_batch_prompt_path(output_dir, batch_id);
    let stdout_path = responsive_steward_batch_stdout_path(output_dir, batch_id);
    let stderr_path = responsive_steward_batch_stderr_path(output_dir, batch_id);
    let elapsed_ms = derive_batch_elapsed_ms_from_artifacts(&evidence_path, &result_path);
    let result_path_display = result_path.display().to_string();
    let stdout_path_display = stdout_path
        .exists()
        .then(|| stdout_path.display().to_string());
    let stderr_path_display = stderr_path
        .exists()
        .then(|| stderr_path.display().to_string());
    write_batch_completion_marker(
        &completion_path,
        batch_id,
        owner_batch,
        CodexInstitutionBatchStatus::Completed,
        elapsed_ms,
        &evidence_path,
        &prompt_path,
        Some(&result_path_display),
        stdout_path_display.as_deref(),
        stderr_path_display.as_deref(),
    )?;

    Ok(Some(ReusableBatch {
        status: CodexInstitutionBatchStatus::Completed,
        elapsed_ms,
        marker_written: true,
        result_path: Some(result_path_display),
        stdout_path: stdout_path_display,
        stderr_path: stderr_path_display,
        inferences: Some(inferences),
        error: None,
    }))
}

fn load_batch_completion(path: &Path) -> Result<Option<CodexInstitutionBatchCompletion>> {
    if !path.exists() {
        return Ok(None);
    }

    let file = File::open(path)
        .with_context(|| format!("failed to open batch completion {}", path.display()))?;
    let completion = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("failed to parse batch completion {}", path.display()))?;

    Ok(Some(completion))
}

fn completion_matches_batch(
    completion: &CodexInstitutionBatchCompletion,
    batch_id: &str,
    owner_batch: &[UnresolvedOwnerCandidate],
) -> bool {
    completion.batch_id == batch_id
        && completion.owner_count == owner_batch.len()
        && completion.requested_owners
            == owner_batch
                .iter()
                .map(|owner| owner.requested_owner.clone())
                .collect::<Vec<_>>()
}

fn completion_is_reusable_for_run(
    status: CodexInstitutionBatchStatus,
    write_evidence_only: bool,
) -> bool {
    status == CodexInstitutionBatchStatus::Completed
        || (write_evidence_only && status == CodexInstitutionBatchStatus::EvidenceOnly)
}

fn write_batch_completion_marker(
    completion_path: &Path,
    batch_id: &str,
    owner_batch: &[UnresolvedOwnerCandidate],
    status: CodexInstitutionBatchStatus,
    elapsed_ms: u64,
    evidence_path: &Path,
    prompt_path: &Path,
    result_path: Option<&str>,
    stdout_path: Option<&str>,
    stderr_path: Option<&str>,
) -> Result<()> {
    let completion = CodexInstitutionBatchCompletion {
        batch_id: batch_id.to_owned(),
        owner_count: owner_batch.len(),
        requested_owners: owner_batch
            .iter()
            .map(|owner| owner.requested_owner.clone())
            .collect(),
        elapsed_ms,
        status,
        evidence_path: evidence_path.display().to_string(),
        prompt_path: prompt_path.display().to_string(),
        result_path: result_path.map(str::to_owned),
        stdout_path: stdout_path.map(str::to_owned),
        stderr_path: stderr_path.map(str::to_owned),
    };
    write_json_atomic(completion_path, &completion)
}

fn write_batch_owner_records(
    output_dir: &Path,
    owner_batch: &[UnresolvedOwnerCandidate],
    registry_path: &Path,
    codex_model: &str,
    codex_reasoning_effort: &str,
    batch_id: &str,
    evidence_path: &Path,
    prompt_path: &Path,
    completion_path: &Path,
    result_path: Option<&str>,
    stdout_path: Option<&str>,
    stderr_path: Option<&str>,
    batch_elapsed_ms: u64,
    batch_status: CodexInstitutionBatchStatus,
    batch_inferences: Option<&BTreeMap<String, CodexInstitutionInference>>,
    batch_error: Option<&str>,
    overwrite: bool,
) -> Result<BatchRecordWriteCounts> {
    let mut counts = BatchRecordWriteCounts::default();

    for owner in owner_batch {
        let analysis = match batch_status {
            CodexInstitutionBatchStatus::EvidenceOnly => {
                counts.evidence_only_records += 1;
                CodexInstitutionAnalysis {
                    status: CodexInstitutionAnalysisStatus::EvidenceOnly,
                    codex_model: codex_model.to_owned(),
                    codex_reasoning_effort: codex_reasoning_effort.to_owned(),
                    inference: None,
                    error: None,
                }
            }
            CodexInstitutionBatchStatus::Completed => {
                let inference = batch_inferences
                    .and_then(|inferences| inferences.get(&owner.requested_owner))
                    .cloned()
                    .with_context(|| {
                        format!(
                            "missing Codex inference for requested_owner {} in {}",
                            owner.requested_owner, batch_id
                        )
                    })?;
                counts.completed_records += 1;
                match inference.responsiveness_assessment {
                    ResponsivenessAssessment::LikelyResponsive => {
                        counts.likely_responsive_steward_records += 1;
                    }
                    ResponsivenessAssessment::Unclear => {
                        counts.unclear_steward_records += 1;
                    }
                    ResponsivenessAssessment::UnlikelyResponsive => {
                        counts.unlikely_responsive_steward_records += 1;
                    }
                }
                match inference.recommended_registry_action {
                    InstitutionRegistryAction::AddNewResponsiveSteward => {
                        counts.suggested_add_new_responsive_steward_records += 1;
                    }
                    InstitutionRegistryAction::AddAliasToExistingResponsiveSteward => {
                        counts.suggested_add_alias_records += 1;
                    }
                    InstitutionRegistryAction::NoRegistryChange
                    | InstitutionRegistryAction::Unclear => {}
                }
                CodexInstitutionAnalysis {
                    status: CodexInstitutionAnalysisStatus::Completed,
                    codex_model: codex_model.to_owned(),
                    codex_reasoning_effort: codex_reasoning_effort.to_owned(),
                    inference: Some(inference),
                    error: None,
                }
            }
            CodexInstitutionBatchStatus::Error => {
                counts.error_records += 1;
                CodexInstitutionAnalysis {
                    status: CodexInstitutionAnalysisStatus::Error,
                    codex_model: codex_model.to_owned(),
                    codex_reasoning_effort: codex_reasoning_effort.to_owned(),
                    inference: None,
                    error: batch_error.map(str::to_owned),
                }
            }
        };

        let record = CodexInstitutionCandidateRecord {
            requested_owner: owner.requested_owner.clone(),
            package_count: owner.package_count,
            canonical_repo_count: owner.canonical_repo_count,
            sample_repo_slugs: owner.sample_repo_slugs.clone(),
            sample_package_ids: owner.sample_package_ids.clone(),
            sample_input_names: owner.sample_input_names.clone(),
            batch_id: batch_id.to_owned(),
            evidence_path: evidence_path.display().to_string(),
            prompt_path: prompt_path.display().to_string(),
            completion_path: completion_path.display().to_string(),
            registry_path: registry_path.display().to_string(),
            result_path: result_path.map(str::to_owned),
            stdout_path: stdout_path.map(str::to_owned),
            stderr_path: stderr_path.map(str::to_owned),
            batch_elapsed_ms,
            analysis,
        };

        let record_path = responsive_steward_record_path(output_dir, &owner.requested_owner);
        if record_path.exists() && !overwrite {
            counts.skipped_records += 1;
        } else {
            write_json_atomic(&record_path, &record)?;
            counts.written_records += 1;
        }
    }

    Ok(counts)
}

fn repo_owner_from_slug(repo_slug: &str) -> Option<String> {
    repo_slug
        .split_once('/')
        .map(|(owner, _)| owner.to_ascii_lowercase())
}

fn build_codex_prompt(evidence_path: &Path, registry_path: &Path, owner_count: usize) -> String {
    format!(
        "Read the batch owner evidence at {} and the current responsive-steward registry at {}.\nThe batch evidence file contains {} unresolved GitHub owners under the `owners` field.\nFor each owner, classify `responsiveness_assessment` as exactly one of `likely_responsive`, `unclear`, or `unlikely_responsive`.\nUse `likely_responsive` when the owner itself or a clearly mapped upstream steward looks durable, reachable, and plausibly resourced enough to respond to a security-critical bug on a reasonable timeline.\nUse `unclear` when the evidence is mixed, incomplete, or ambiguous.\nUse `unlikely_responsive` when the owner looks fragile, personal, abandoned, or otherwise unlikely to provide a durable response path.\nA responsive steward can be a company, foundation, government body, academic institution, nonprofit, standards body, durable consortium, or durably governed project with a clear institutional home.\nThis owner list comes from curated package metadata and has already been filtered by distro package maintainers, so treat it as a curated list of real upstream names rather than an adversarial namespace. Use the provided evidence and your general knowledge only. Do not browse the web or rely on live search for this task.\nBe conservative. A loose vanity namespace or one-person personal handle does not qualify on its own. But the official GitHub owner itself may be the responsive steward when it is the long-lived, public upstream home of the project.\nTreat official language/project organizations as valid responsive stewards when they are the recognized upstream home with durable public governance or a long-lived maintainer team. Treat official subproject organizations as valid responsive stewards when they are the stable upstream home for that subproject, especially when they sit inside a broader ecosystem that already has known durable stewardship.\nDo not require a separate corporate or foundation parent when the project org itself is the real public-facing steward. That means owners such as `clojure` can qualify as the responsive steward for the Clojure language project, and owners such as `haskell-gi` can qualify as the responsive steward for that upstream subproject if the org is the official long-lived home.\nIf `responsiveness_assessment` is `likely_responsive` and the owner should enter the checked-in registry, set `recommended_registry_action` accordingly. Otherwise use `no_registry_change` or `unclear`.\nIf the owner itself is not the best steward label but clearly maps to one, set the responsive steward fields to that better steward. Haskell Foundation, official language foundations, official language core teams, and academically hosted software collections with a clear operating organization can qualify.\nReturn a single JSON object with a `results` array. Include exactly one result per owner in the batch. Preserve each `requested_owner` value exactly as it appears in the evidence file.",
        evidence_path.display(),
        registry_path.display(),
        owner_count
    )
}

fn codex_output_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["results"],
        "properties": {
            "results": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "requested_owner",
                        "responsiveness_assessment",
                        "confidence",
                        "recommended_registry_action",
                        "responsive_steward_name",
                        "responsive_steward_kind",
                        "suggested_responsive_steward_slug",
                        "suggested_primary_github_owner",
                        "suggested_github_owner_aliases",
                        "suggested_domains",
                        "existing_registry_responsive_steward_slug",
                        "rationale"
                    ],
                    "properties": {
                        "requested_owner": { "type": "string" },
                        "responsiveness_assessment": {
                            "type": "string",
                            "enum": [
                                "likely_responsive",
                                "unclear",
                                "unlikely_responsive"
                            ]
                        },
                        "confidence": {
                            "type": "string",
                            "enum": ["low", "medium", "high"]
                        },
                        "recommended_registry_action": {
                            "type": "string",
                            "enum": [
                                "add_new_responsive_steward",
                                "add_alias_to_existing_responsive_steward",
                                "no_registry_change",
                                "unclear"
                            ]
                        },
                        "responsive_steward_name": { "type": "string" },
                        "responsive_steward_kind": {
                            "type": "string",
                            "enum": [
                                "corporation",
                                "foundation",
                                "government",
                                "academic",
                                "nonprofit",
                                "consortium",
                                "project_org",
                                "community_org",
                                "standards_body",
                                "other",
                                "unknown"
                            ]
                        },
                        "suggested_responsive_steward_slug": { "type": "string" },
                        "suggested_primary_github_owner": { "type": "string" },
                        "suggested_github_owner_aliases": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "suggested_domains": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "existing_registry_responsive_steward_slug": { "type": "string" },
                        "rationale": { "type": "string" }
                    }
                }
            }
        }
    })
}

fn ensure_codex_available(codex_bin: &Path) -> Result<()> {
    let status = Command::new(codex_bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("failed to execute Codex CLI {}", codex_bin.display()))?;
    if !status.success() {
        bail!("Codex CLI {} is not available", codex_bin.display());
    }

    Ok(())
}

fn run_codex_responsive_steward_analysis(
    codex_bin: &Path,
    codex_model: &str,
    codex_reasoning_effort: &str,
    workspace_root: &Path,
    schema_path: &Path,
    prompt: &str,
    result_path: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
    owner_batch: &[UnresolvedOwnerCandidate],
) -> Result<BTreeMap<String, CodexInstitutionInference>> {
    if let Some(parent) = result_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory {}", parent.display()))?;
    }
    fs::remove_file(result_path).ok();

    let mut command = Command::new(codex_bin);
    command
        .arg("exec")
        .arg("--skip-git-repo-check")
        .arg("--ephemeral")
        .arg("--sandbox")
        .arg("read-only")
        .arg("--color")
        .arg("never")
        .arg("-C")
        .arg(workspace_root)
        .arg("--output-schema")
        .arg(schema_path)
        .arg("--output-last-message")
        .arg(result_path)
        .arg("--model")
        .arg(codex_model)
        .arg("--config")
        .arg(format!(
            "model_reasoning_effort={:?}",
            codex_reasoning_effort
        ))
        .arg("-");

    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start Codex CLI {}", codex_bin.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(prompt.as_bytes())
            .context("failed to write prompt to Codex stdin")?;
    }

    let output = child
        .wait_with_output()
        .context("failed to wait for Codex CLI")?;
    write_text_atomic(stdout_path, &String::from_utf8_lossy(&output.stdout))?;
    write_text_atomic(stderr_path, &String::from_utf8_lossy(&output.stderr))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let details = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        bail!("codex exec failed: {}", details);
    }

    load_codex_batch_inference_from_result_path(result_path, owner_batch)
}

fn load_codex_batch_inference_from_result_path(
    result_path: &Path,
    owner_batch: &[UnresolvedOwnerCandidate],
) -> Result<BTreeMap<String, CodexInstitutionInference>> {
    let file = File::open(result_path)
        .with_context(|| format!("failed to open Codex output {}", result_path.display()))?;
    let mut inference: CodexInstitutionBatchInference =
        serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("failed to parse Codex output {}", result_path.display()))?;
    normalize_codex_batch_inference(&mut inference);
    validate_codex_batch_inference(&inference, owner_batch)
}

fn normalize_codex_batch_inference(inference: &mut CodexInstitutionBatchInference) {
    for result in &mut inference.results {
        result.requested_owner = normalize_token(&result.requested_owner);
        normalize_codex_inference(&mut result.inference);
    }
}

fn validate_codex_batch_inference(
    inference: &CodexInstitutionBatchInference,
    owner_batch: &[UnresolvedOwnerCandidate],
) -> Result<BTreeMap<String, CodexInstitutionInference>> {
    let expected = owner_batch
        .iter()
        .map(|owner| owner.requested_owner.clone())
        .collect::<BTreeSet<_>>();
    let mut actual = BTreeSet::new();
    let mut mapped = BTreeMap::new();

    for result in &inference.results {
        if !actual.insert(result.requested_owner.clone()) {
            bail!(
                "Codex returned duplicate requested_owner {}",
                result.requested_owner
            );
        }
        mapped.insert(result.requested_owner.clone(), result.inference.clone());
    }

    if actual != expected {
        let missing = expected
            .difference(&actual)
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        let unexpected = actual
            .difference(&expected)
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        bail!(
            "Codex batch results did not match expected owners: missing=[{}] unexpected=[{}]",
            missing,
            unexpected
        );
    }

    Ok(mapped)
}

fn normalize_codex_inference(inference: &mut CodexInstitutionInference) {
    inference.responsive_steward_name = inference.responsive_steward_name.trim().to_owned();
    inference.suggested_responsive_steward_slug =
        normalize_token(&inference.suggested_responsive_steward_slug);
    inference.suggested_primary_github_owner =
        normalize_token(&inference.suggested_primary_github_owner);
    inference.existing_registry_responsive_steward_slug =
        normalize_token(&inference.existing_registry_responsive_steward_slug);
    inference.rationale = inference.rationale.trim().to_owned();
    inference.suggested_github_owner_aliases = inference
        .suggested_github_owner_aliases
        .iter()
        .map(|item| normalize_token(item))
        .filter(|item| !item.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    inference.suggested_domains = inference
        .suggested_domains
        .iter()
        .map(|item| normalize_domain(item))
        .filter(|item| !item.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
}

fn normalize_token(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn normalize_domain(value: &str) -> String {
    let normalized = normalize_token(value);
    normalized
        .strip_prefix("www.")
        .unwrap_or(&normalized)
        .to_owned()
}

fn absolute_path(path: &Path, workspace_root: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root.join(path)
    }
}

fn responsive_steward_record_path(output_dir: &Path, requested_owner: &str) -> PathBuf {
    output_dir
        .join("owners")
        .join(format!("{requested_owner}.json"))
}

fn responsive_steward_batch_completion_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-complete.json"))
}

fn responsive_steward_batch_evidence_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-evidence.json"))
}

fn responsive_steward_batch_prompt_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-prompt.txt"))
}

fn responsive_steward_batch_result_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-result.json"))
}

fn responsive_steward_batch_stdout_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-stdout.txt"))
}

fn responsive_steward_batch_stderr_path(output_dir: &Path, batch_id: &str) -> PathBuf {
    output_dir
        .join("batches")
        .join(format!("{batch_id}-stderr.txt"))
}

fn derive_batch_elapsed_ms_from_artifacts(evidence_path: &Path, result_path: &Path) -> u64 {
    let Ok(evidence_modified) = modified_time(evidence_path) else {
        return 0;
    };
    let Ok(result_modified) = modified_time(result_path) else {
        return 0;
    };
    let Ok(duration) = result_modified.duration_since(evidence_modified) else {
        return 0;
    };

    duration.as_millis() as u64
}

fn modified_time(path: &Path) -> Result<SystemTime> {
    let metadata =
        fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
    metadata
        .modified()
        .with_context(|| format!("failed to read modified time for {}", path.display()))
}

fn write_text_atomic(output_path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory {}", parent.display()))?;
    }

    let tmp_path = temp_path_for(output_path)?;
    let mut file = File::create(&tmp_path)
        .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("failed to write {}", output_path.display()))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    #[test]
    fn normalizes_codex_inference_fields() {
        let mut inference = CodexInstitutionInference {
            responsiveness_assessment: ResponsivenessAssessment::LikelyResponsive,
            confidence: InstitutionCandidateConfidence::High,
            recommended_registry_action:
                InstitutionRegistryAction::AddAliasToExistingResponsiveSteward,
            responsive_steward_name: " Intel ".to_owned(),
            responsive_steward_kind: InstitutionKind::Corporation,
            suggested_responsive_steward_slug: " Intel ".to_owned(),
            suggested_primary_github_owner: " Intel ".to_owned(),
            suggested_github_owner_aliases: vec![
                "01Org".to_owned(),
                "01org".to_owned(),
                " ".to_owned(),
            ],
            suggested_domains: vec![
                "WWW.Intel.com".to_owned(),
                "intel.com".to_owned(),
                " ".to_owned(),
            ],
            existing_registry_responsive_steward_slug: " Intel ".to_owned(),
            rationale: "  clear responsive steward  ".to_owned(),
        };

        normalize_codex_inference(&mut inference);
        assert_eq!(inference.responsive_steward_name, "Intel");
        assert_eq!(inference.suggested_responsive_steward_slug, "intel");
        assert_eq!(inference.suggested_primary_github_owner, "intel");
        assert_eq!(inference.existing_registry_responsive_steward_slug, "intel");
        assert_eq!(inference.suggested_github_owner_aliases, vec!["01org"]);
        assert_eq!(inference.suggested_domains, vec!["intel.com"]);
        assert_eq!(inference.rationale, "clear responsive steward");
    }

    #[test]
    fn prompt_mentions_curated_list_and_assessment_states() {
        let prompt = build_codex_prompt(
            Path::new("/tmp/evidence.json"),
            Path::new("/tmp/registry.json"),
            50,
        );

        assert!(prompt.contains("curated list of real upstream names"));
        assert!(prompt.contains("filtered by distro package maintainers"));
        assert!(prompt.contains("Do not browse the web or rely on live search"));
        assert!(prompt.contains("responsiveness_assessment"));
        assert!(prompt.contains("likely_responsive"));
        assert!(prompt.contains("unlikely_responsive"));
        assert!(prompt.contains("official GitHub owner itself may be the responsive steward"));
        assert!(prompt.contains("owners such as `clojure` can qualify"));
    }

    #[test]
    fn validates_batch_inference_owner_coverage() {
        let owner_batch = vec![
            UnresolvedOwnerCandidate {
                requested_owner: "fcitx".to_owned(),
                package_count: 2,
                canonical_repo_count: 1,
                sample_repo_slugs: vec!["fcitx/fcitx5".to_owned()],
                sample_package_ids: vec!["pkg-a@1".to_owned()],
                sample_input_names: vec!["debian-bookworm".to_owned()],
                sample_homepages: vec!["https://github.com/fcitx/fcitx5".to_owned()],
            },
            UnresolvedOwnerCandidate {
                requested_owner: "gridcf".to_owned(),
                package_count: 1,
                canonical_repo_count: 1,
                sample_repo_slugs: vec!["gridcf/gfal2".to_owned()],
                sample_package_ids: vec!["pkg-b@1".to_owned()],
                sample_input_names: vec!["debian-bookworm".to_owned()],
                sample_homepages: vec!["https://github.com/gridcf/gfal2".to_owned()],
            },
        ];
        let inference = CodexInstitutionBatchInference {
            results: vec![CodexInstitutionBatchInferenceResult {
                requested_owner: "fcitx".to_owned(),
                inference: CodexInstitutionInference {
                    responsiveness_assessment: ResponsivenessAssessment::Unclear,
                    confidence: InstitutionCandidateConfidence::High,
                    recommended_registry_action: InstitutionRegistryAction::NoRegistryChange,
                    responsive_steward_name: "Fcitx".to_owned(),
                    responsive_steward_kind: InstitutionKind::ProjectOrg,
                    suggested_responsive_steward_slug: "".to_owned(),
                    suggested_primary_github_owner: "fcitx".to_owned(),
                    suggested_github_owner_aliases: Vec::new(),
                    suggested_domains: Vec::new(),
                    existing_registry_responsive_steward_slug: "".to_owned(),
                    rationale: "project namespace".to_owned(),
                },
            }],
        };

        let error = validate_codex_batch_inference(&inference, &owner_batch).unwrap_err();
        assert!(error.to_string().contains("missing=[gridcf] unexpected=[]"));
    }

    #[test]
    fn loads_unresolved_owner_candidates_from_unique_package_records() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("05-known-responsive-stewards");
        fs::create_dir_all(input_dir.join("debian-bookworm")).unwrap();
        fs::create_dir_all(input_dir.join("ubuntu-jammy")).unwrap();

        fs::write(
            input_dir.join("debian-bookworm/pkg-a.json"),
            r#"
{
  "package_id": "pkg-a@1",
  "input_name": "debian-bookworm",
  "homepage": "https://github.com/fcitx/fcitx5",
  "normalized_github_url": "https://github.com/fcitx/fcitx5",
  "canonical_repo_slug": "fcitx/fcitx5",
  "requested_owner": "fcitx",
  "analysis_lane": "needs_github_resolution"
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("ubuntu-jammy/pkg-b.json"),
            r#"
{
  "package_id": "pkg-b@1",
  "input_name": "ubuntu-jammy",
  "homepage": "https://github.com/fcitx/fcitx5-configtool",
  "normalized_github_url": "https://github.com/fcitx/fcitx5-configtool",
  "canonical_repo_slug": "fcitx/fcitx5-configtool",
  "requested_owner": "fcitx",
  "analysis_lane": "needs_github_resolution"
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("ubuntu-jammy/pkg-c.json"),
            r#"
{
  "package_id": "pkg-c@1",
  "input_name": "ubuntu-jammy",
  "homepage": "https://github.com/google/googletest",
  "normalized_github_url": "https://github.com/google/googletest",
  "canonical_repo_slug": "google/googletest",
  "requested_owner": "google",
  "analysis_lane": "fast_path_skip"
}
"#,
        )
        .unwrap();

        let owners = load_unresolved_owner_candidates(&input_dir).unwrap();

        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].requested_owner, "fcitx");
        assert_eq!(owners[0].package_count, 2);
        assert_eq!(owners[0].canonical_repo_count, 2);
        assert_eq!(
            owners[0].sample_repo_slugs,
            vec![
                "fcitx/fcitx5".to_owned(),
                "fcitx/fcitx5-configtool".to_owned()
            ]
        );
    }

    #[test]
    fn writes_evidence_only_analysis_records_in_batches() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("05-known-responsive-stewards");
        let registry_path = temp_dir.path().join("pipeline/responsive-stewards.json");
        fs::create_dir_all(input_dir.join("debian-bookworm")).unwrap();
        fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
        fs::write(
            &registry_path,
            r#"
{
  "responsive_stewards": [
    {
      "responsive_steward_slug": "intel",
      "display_name": "Intel",
      "primary_github_owner": "intel",
      "github_owner_aliases": ["01org"]
    }
  ]
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("debian-bookworm/pkg-a.json"),
            r#"
{
  "package_id": "pkg-a@1",
  "input_name": "debian-bookworm",
  "homepage": "https://github.com/fcitx/fcitx5",
  "normalized_github_url": "https://github.com/fcitx/fcitx5",
  "canonical_repo_slug": "fcitx/fcitx5",
  "requested_owner": "fcitx",
  "analysis_lane": "needs_github_resolution"
}
"#,
        )
        .unwrap();
        fs::write(
            input_dir.join("debian-bookworm/pkg-b.json"),
            r#"
{
  "package_id": "pkg-b@1",
  "input_name": "debian-bookworm",
  "homepage": "https://github.com/gridcf/gfal2",
  "normalized_github_url": "https://github.com/gridcf/gfal2",
  "canonical_repo_slug": "gridcf/gfal2",
  "requested_owner": "gridcf",
  "analysis_lane": "needs_github_resolution"
}
"#,
        )
        .unwrap();

        let output_dir = temp_dir.path().join("08-llm-responsive-stewards");
        run(
            &input_dir,
            &registry_path,
            &output_dir,
            Some(2),
            10,
            Path::new("codex"),
            "gpt-5.4",
            "medium",
            true,
            true,
        )
        .unwrap();

        let summary_path = output_dir.join("summary.json");
        let file = File::open(summary_path).unwrap();
        let summary: CodexInstitutionCandidateSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.total_unresolved_owners, 2);
        assert_eq!(summary.evidence_only_batches, 1);
        assert_eq!(summary.evidence_only_records, 2);
        assert_eq!(summary.selected_batches, 1);
        assert_eq!(summary.reused_batches, 0);
        assert_eq!(summary.reused_records, 0);
        assert_eq!(summary.codex_model, "gpt-5.4");
        assert_eq!(summary.codex_reasoning_effort, "medium");
        assert_eq!(summary.batch_summaries.len(), 1);
        assert_eq!(
            summary.batch_summaries[0].status,
            CodexInstitutionBatchStatus::EvidenceOnly
        );
        assert!(!summary.batch_summaries[0].reused);
        assert!(
            summary.batch_summaries[0]
                .completion_path
                .ends_with("batch-0001-complete.json")
        );

        let owner_path = output_dir.join("owners/fcitx.json");
        let file = File::open(owner_path).unwrap();
        let record: CodexInstitutionCandidateRecord =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(
            record.analysis.status,
            CodexInstitutionAnalysisStatus::EvidenceOnly
        );
        assert_eq!(record.batch_id, "batch-0001");
        assert_eq!(record.stdout_path, None);
        assert_eq!(record.stderr_path, None);
        assert_eq!(
            record.batch_elapsed_ms,
            summary.batch_summaries[0].elapsed_ms
        );
        assert!(record.evidence_path.ends_with("batch-0001-evidence.json"));
        assert!(record.prompt_path.ends_with("batch-0001-prompt.txt"));
        assert!(record.completion_path.ends_with("batch-0001-complete.json"));
        assert_eq!(record.analysis.codex_model, "gpt-5.4");
        assert_eq!(record.analysis.codex_reasoning_effort, "medium");
    }

    #[test]
    fn reuses_completed_batch_from_existing_result_without_rerunning_codex() {
        let temp_dir = tempdir().unwrap();
        let input_dir = temp_dir.path().join("05-known-responsive-stewards");
        let registry_path = temp_dir.path().join("pipeline/responsive-stewards.json");
        let output_dir = temp_dir.path().join("08-llm-responsive-stewards");
        fs::create_dir_all(input_dir.join("debian-bookworm")).unwrap();
        fs::create_dir_all(output_dir.join("batches")).unwrap();
        fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
        fs::write(&registry_path, r#"{ "responsive_stewards": [] }"#).unwrap();
        fs::write(
            input_dir.join("debian-bookworm/pkg-a.json"),
            r#"
{
  "package_id": "pkg-a@1",
  "input_name": "debian-bookworm",
  "homepage": "https://github.com/fcitx/fcitx5",
  "normalized_github_url": "https://github.com/fcitx/fcitx5",
  "canonical_repo_slug": "fcitx/fcitx5",
  "requested_owner": "fcitx",
  "analysis_lane": "needs_github_resolution"
}
"#,
        )
        .unwrap();

        let evidence_path = output_dir.join("batches/batch-0001-evidence.json");
        let prompt_path = output_dir.join("batches/batch-0001-prompt.txt");
        let result_path = output_dir.join("batches/batch-0001-result.json");
        let stdout_path = output_dir.join("batches/batch-0001-stdout.txt");
        let stderr_path = output_dir.join("batches/batch-0001-stderr.txt");
        fs::write(
            &evidence_path,
            r#"{ "batch_id": "batch-0001", "owner_count": 1, "owners": [] }"#,
        )
        .unwrap();
        fs::write(&prompt_path, "prompt").unwrap();
        fs::write(
            &result_path,
            r#"
{
  "results": [
    {
      "requested_owner": "fcitx",
      "responsiveness_assessment": "likely_responsive",
      "confidence": "high",
      "recommended_registry_action": "add_new_responsive_steward",
      "responsive_steward_name": "Fcitx",
      "responsive_steward_kind": "project_org",
      "suggested_responsive_steward_slug": "fcitx",
      "suggested_primary_github_owner": "fcitx",
      "suggested_github_owner_aliases": [],
      "suggested_domains": [],
      "existing_registry_responsive_steward_slug": "",
      "rationale": "official upstream"
    }
  ]
}
"#,
        )
        .unwrap();
        fs::write(&stdout_path, "{\"results\":[]}").unwrap();
        fs::write(&stderr_path, "codex transcript").unwrap();

        let codex_invocation_marker = temp_dir.path().join("codex-invoked.txt");
        let fake_codex = temp_dir.path().join("fake-codex.sh");
        fs::write(
            &fake_codex,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  exit 0\nfi\necho invoked > {}\nexit 99\n",
                codex_invocation_marker.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&fake_codex).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_codex, permissions).unwrap();

        run(
            &input_dir,
            &registry_path,
            &output_dir,
            Some(1),
            50,
            &fake_codex,
            "gpt-5.4-mini",
            "medium",
            false,
            false,
        )
        .unwrap();

        assert!(!codex_invocation_marker.exists());
        let completion_path = output_dir.join("batches/batch-0001-complete.json");
        assert!(completion_path.exists());

        let file = File::open(output_dir.join("summary.json")).unwrap();
        let summary: CodexInstitutionCandidateSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.selected_batches, 1);
        assert_eq!(summary.completed_batches, 1);
        assert_eq!(summary.reused_batches, 1);
        assert_eq!(summary.reused_records, 1);
        assert_eq!(summary.batched_owners, 0);
        assert_eq!(summary.completed_records, 1);
        assert_eq!(summary.likely_responsive_steward_records, 1);
        assert_eq!(summary.unclear_steward_records, 0);
        assert_eq!(summary.unlikely_responsive_steward_records, 0);
        assert_eq!(summary.written_records, 1);
        assert_eq!(summary.skipped_records, 0);
        assert_eq!(summary.written_batch_artifacts, 1);
        assert!(summary.batch_summaries[0].reused);

        run(
            &input_dir,
            &registry_path,
            &output_dir,
            Some(1),
            50,
            &fake_codex,
            "gpt-5.4-mini",
            "medium",
            false,
            false,
        )
        .unwrap();

        let file = File::open(output_dir.join("summary.json")).unwrap();
        let summary: CodexInstitutionCandidateSummary =
            serde_json::from_reader(BufReader::new(file)).unwrap();
        assert_eq!(summary.reused_batches, 1);
        assert_eq!(summary.reused_records, 1);
        assert_eq!(summary.batched_owners, 0);
        assert_eq!(summary.completed_records, 1);
        assert_eq!(summary.written_records, 0);
        assert_eq!(summary.skipped_records, 1);
        assert_eq!(summary.written_batch_artifacts, 0);
        assert!(summary.batch_summaries[0].reused);
    }
}
