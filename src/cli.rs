use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use crate::pipeline;

const DEFAULT_INPUT_MANIFEST: &str = "pipeline/inputs.json";
const DEFAULT_RAW_ARCHIVES_DIR: &str = "pipeline/steps/00-raw-archives";
const DEFAULT_RAW_EXTRACTIONS_DIR: &str = "pipeline/steps/01-raw";
const DEFAULT_PACKAGE_OUTPUT_DIR: &str = "pipeline/steps/02-packages";
const DEFAULT_HOMEPAGE_DOMAIN_SUMMARY: &str = "pipeline/steps/03-homepage-domains/summary.json";
const DEFAULT_GITHUB_HOMEPAGE_OUTPUT_DIR: &str = "pipeline/steps/04-github-homepages";
const DEFAULT_RESPONSIVE_STEWARD_REGISTRY: &str = "pipeline/responsive-stewards.json";
const DEFAULT_KNOWN_RESPONSIVE_STEWARD_OUTPUT_DIR: &str =
    "pipeline/steps/05-known-responsive-stewards";
const DEFAULT_GITHUB_REPOSITORY_OUTPUT_DIR: &str = "pipeline/steps/06-github-repositories";
const DEFAULT_INSTITUTIONAL_HOME_OUTPUT_DIR: &str = "pipeline/steps/07-institutional-homes";
const DEFAULT_LLM_RESPONSIVE_STEWARD_OUTPUT_DIR: &str = "pipeline/steps/08-llm-responsive-stewards";
const DEFAULT_GITHUB_OWNER_PROFILE_OUTPUT_DIR: &str = "pipeline/steps/09-github-owner-profiles";
const DEFAULT_GH_BIN: &str = "gh";
const DEFAULT_CODEX_BIN: &str = "codex";
const DEFAULT_CODEX_MODEL: &str = "gpt-5.4-mini";
const DEFAULT_CODEX_REASONING_EFFORT: &str = "medium";
const DEFAULT_RESPONSIVE_STEWARD_MAX_OWNERS: usize = 150;
const DEFAULT_OWNER_PROFILE_MAX_OWNERS: usize = 50;
const DEFAULT_RESPONSIVE_STEWARD_BATCH_SIZE: usize = 50;

/// Parse CLI arguments and dispatch the selected pipeline command.
pub(crate) fn run() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::CheckPrerequisites => pipeline::check_prerequisites::run(),
        Commands::RunPipeline(args) => pipeline::run_pipeline::run(
            &args.manifest,
            &args.raw_archives_dir,
            &args.raw_extractions_dir,
            &args.package_output_dir,
            &args.homepage_domain_summary,
            &args.github_homepage_output_dir,
            &args.responsive_steward_registry,
            &args.known_responsive_steward_output_dir,
            &args.llm_responsive_steward_output_dir,
            &args.github_owner_profile_output_dir,
            &args.gh_bin,
            &args.codex_bin,
            &args.codex_model,
            &args.codex_reasoning_effort,
            args.responsive_steward_max_owners,
            args.responsive_steward_batch_size,
            args.owner_profile_max_owners,
            args.overwrite,
        ),
        Commands::FetchRawInputs(args) => {
            pipeline::fetch_raw_inputs::run(&args.manifest, &args.output_dir, args.overwrite)
        }
        Commands::ExtractRawInputs(args) => pipeline::extract_raw_inputs::run(
            &args.manifest,
            &args.input_dir,
            &args.output_dir,
            args.overwrite,
        ),
        Commands::IngestPackages(args) => pipeline::ingest_packages::run(
            &args.input,
            args.input_name.as_deref(),
            &args.output_dir,
            args.overwrite,
        ),
        Commands::AnalyzeHomepageDomains(args) => {
            pipeline::analyze_homepage_domains::run(&args.input_dir, &args.output_path)
        }
        Commands::NormalizeGithubHomepages(args) => pipeline::normalize_github_homepages::run(
            &args.input_dir,
            &args.output_dir,
            args.overwrite,
        ),
        Commands::ClassifyKnownResponsiveStewards(args) => {
            pipeline::classify_known_responsive_stewards::run(
                &args.input_dir,
                &args.registry,
                &args.output_dir,
                args.overwrite,
            )
        }
        Commands::AnalyzeResponsiveStewards(args) => pipeline::analyze_responsive_stewards::run(
            &args.input_dir,
            &args.registry,
            &args.output_dir,
            args.max_owners,
            args.batch_size,
            &args.codex_bin,
            &args.codex_model,
            &args.codex_reasoning_effort,
            args.write_evidence_only,
            args.overwrite,
        ),
        Commands::InspectGithubOwnerProfiles(args) => pipeline::inspect_github_owner_profiles::run(
            &args.input_dir,
            &args.output_dir,
            &args.gh_bin,
            args.max_owners,
            args.overwrite,
        ),
        Commands::InspectGithubRepositories(args) => pipeline::inspect_github_repositories::run(
            &args.input_dir,
            &args.output_dir,
            &args.gh_bin,
            args.max_repos,
            args.overwrite,
        ),
        Commands::InferInstitutionalHomes(args) => pipeline::infer_institutional_homes::run(
            &args.input_dir,
            &args.output_dir,
            args.overwrite,
        ),
    }
}

#[derive(Parser, Debug)]
#[command(name = "pkgpulse")]
#[command(
    about = "A pipeline for characterizing upstream package stewards by likely responsiveness"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Verify that required external CLI tools are installed.
    CheckPrerequisites,
    /// Run the current active pipeline end to end with bounded expensive stages.
    RunPipeline(RunPipelineArgs),
    /// Download raw Packages.gz inputs defined in the manifest.
    FetchRawInputs(FetchRawInputsArgs),
    /// Extract downloaded Packages.gz inputs into plain Packages files.
    ExtractRawInputs(ExtractRawInputsArgs),
    /// Parse a plain Packages file into per-package JSON artifacts.
    IngestPackages(IngestPackagesArgs),
    /// Analyze homepage host distribution across stage-2 package JSON files.
    AnalyzeHomepageDomains(AnalyzeHomepageDomainsArgs),
    /// Normalize GitHub homepage URLs into canonical GitHub owner or repo URLs.
    NormalizeGithubHomepages(NormalizeGithubHomepagesArgs),
    /// Classify package GitHub links against a checked-in responsive-steward registry.
    ClassifyKnownResponsiveStewards(ClassifyKnownResponsiveStewardsArgs),
    /// Ask an LLM to classify unresolved GitHub owners for responsiveness.
    AnalyzeResponsiveStewards(AnalyzeResponsiveStewardsArgs),
    /// Inspect remaining GitHub owners and classify them as users or organizations.
    InspectGithubOwnerProfiles(InspectGithubOwnerProfilesArgs),
    /// Inspect canonical GitHub repositories with the GitHub CLI.
    InspectGithubRepositories(InspectGithubRepositoriesArgs),
    /// Infer likely institutional homes from GitHub repository inspection outputs.
    InferInstitutionalHomes(InferInstitutionalHomesArgs),
}

#[derive(Args, Debug)]
struct RunPipelineArgs {
    /// Path to the checked-in input manifest.
    #[arg(long, default_value = DEFAULT_INPUT_MANIFEST)]
    manifest: PathBuf,

    /// Directory where compressed raw inputs should be stored.
    #[arg(long, default_value = DEFAULT_RAW_ARCHIVES_DIR)]
    raw_archives_dir: PathBuf,

    /// Directory where extracted Packages files should be written.
    #[arg(long, default_value = DEFAULT_RAW_EXTRACTIONS_DIR)]
    raw_extractions_dir: PathBuf,

    /// Root directory where stage-2 package JSON files should be written.
    #[arg(long, default_value = DEFAULT_PACKAGE_OUTPUT_DIR)]
    package_output_dir: PathBuf,

    /// Output path for the deterministic homepage-host summary JSON.
    #[arg(long, default_value = DEFAULT_HOMEPAGE_DOMAIN_SUMMARY)]
    homepage_domain_summary: PathBuf,

    /// Directory where normalized GitHub homepage records should be written.
    #[arg(long, default_value = DEFAULT_GITHUB_HOMEPAGE_OUTPUT_DIR)]
    github_homepage_output_dir: PathBuf,

    /// Checked-in registry of known responsive stewards and GitHub owner aliases.
    #[arg(long, default_value = DEFAULT_RESPONSIVE_STEWARD_REGISTRY)]
    responsive_steward_registry: PathBuf,

    /// Directory where offline responsive-steward classifications should be written.
    #[arg(long, default_value = DEFAULT_KNOWN_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    known_responsive_steward_output_dir: PathBuf,

    /// Directory where LLM responsiveness records should be written.
    #[arg(long, default_value = DEFAULT_LLM_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    llm_responsive_steward_output_dir: PathBuf,

    /// Directory where GitHub owner profile records should be written.
    #[arg(long, default_value = DEFAULT_GITHUB_OWNER_PROFILE_OUTPUT_DIR)]
    github_owner_profile_output_dir: PathBuf,

    /// GitHub CLI binary to use for GitHub-backed stages.
    #[arg(long, default_value = DEFAULT_GH_BIN)]
    gh_bin: PathBuf,

    /// Codex CLI binary used for non-interactive responsive-steward analysis.
    #[arg(long, default_value = DEFAULT_CODEX_BIN)]
    codex_bin: PathBuf,

    /// Codex model used for responsive-steward analysis.
    #[arg(long, default_value = DEFAULT_CODEX_MODEL)]
    codex_model: String,

    /// Codex reasoning effort used for responsive-steward analysis.
    #[arg(
        long,
        default_value = DEFAULT_CODEX_REASONING_EFFORT,
        value_parser = ["low", "medium", "high", "xhigh"]
    )]
    codex_reasoning_effort: String,

    /// Maximum number of unresolved owners to analyze in the responsive-steward stage.
    #[arg(long, default_value_t = DEFAULT_RESPONSIVE_STEWARD_MAX_OWNERS)]
    responsive_steward_max_owners: usize,

    /// Number of unresolved owners to send in each Codex batch.
    #[arg(long, default_value_t = DEFAULT_RESPONSIVE_STEWARD_BATCH_SIZE)]
    responsive_steward_batch_size: usize,

    /// Maximum number of remaining owners to inspect in the owner-profile stage.
    #[arg(long, default_value_t = DEFAULT_OWNER_PROFILE_MAX_OWNERS)]
    owner_profile_max_owners: usize,

    /// Rewrite stage outputs even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct FetchRawInputsArgs {
    /// Path to the checked-in input manifest.
    #[arg(long, default_value = DEFAULT_INPUT_MANIFEST)]
    manifest: PathBuf,

    /// Directory where compressed raw inputs should be stored.
    #[arg(long, default_value = DEFAULT_RAW_ARCHIVES_DIR)]
    output_dir: PathBuf,

    /// Rewrite archive files even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct ExtractRawInputsArgs {
    /// Path to the checked-in input manifest.
    #[arg(long, default_value = DEFAULT_INPUT_MANIFEST)]
    manifest: PathBuf,

    /// Directory where compressed raw inputs are stored.
    #[arg(long, default_value = DEFAULT_RAW_ARCHIVES_DIR)]
    input_dir: PathBuf,

    /// Directory where extracted Packages files should be written.
    #[arg(long, default_value = DEFAULT_RAW_EXTRACTIONS_DIR)]
    output_dir: PathBuf,

    /// Rewrite extracted files even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct IngestPackagesArgs {
    /// Path to a plain Debian Packages file.
    #[arg(long)]
    input: PathBuf,

    /// Stable directory name for this input set, for example ubuntu-jammy.
    #[arg(long)]
    input_name: Option<String>,

    /// Root directory where stage-2 package JSON files should be written.
    #[arg(long, default_value = DEFAULT_PACKAGE_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// Rewrite JSON files even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct AnalyzeHomepageDomainsArgs {
    /// Directory containing per-input package JSON files from stage 2.
    #[arg(long, default_value = DEFAULT_PACKAGE_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Output path for the deterministic homepage-host summary JSON.
    #[arg(long, default_value = DEFAULT_HOMEPAGE_DOMAIN_SUMMARY)]
    output_path: PathBuf,
}

#[derive(Args, Debug)]
struct NormalizeGithubHomepagesArgs {
    /// Directory containing per-input package JSON files from stage 2.
    #[arg(long, default_value = DEFAULT_PACKAGE_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Directory where normalized GitHub homepage records should be written.
    #[arg(long, default_value = DEFAULT_GITHUB_HOMEPAGE_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// Rewrite normalized GitHub homepage records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct ClassifyKnownResponsiveStewardsArgs {
    /// Directory containing normalized GitHub homepage records.
    #[arg(long, default_value = DEFAULT_GITHUB_HOMEPAGE_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Checked-in registry of known responsive stewards and GitHub owner aliases.
    #[arg(long, default_value = DEFAULT_RESPONSIVE_STEWARD_REGISTRY)]
    registry: PathBuf,

    /// Directory where offline responsive-steward classifications should be written.
    #[arg(long, default_value = DEFAULT_KNOWN_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// Rewrite offline responsive-steward classification records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct AnalyzeResponsiveStewardsArgs {
    /// Directory containing offline responsive-steward classification records.
    #[arg(long, default_value = DEFAULT_KNOWN_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Checked-in registry of known responsive stewards and GitHub owner aliases.
    #[arg(long, default_value = DEFAULT_RESPONSIVE_STEWARD_REGISTRY)]
    registry: PathBuf,

    /// Directory where LLM responsiveness records should be written.
    #[arg(long, default_value = DEFAULT_LLM_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// Maximum number of unresolved owners to analyze during this run.
    #[arg(long)]
    max_owners: Option<usize>,

    /// Number of unresolved owners to send in each Codex batch.
    #[arg(long, default_value_t = 50)]
    batch_size: usize,

    /// Codex CLI binary used for non-interactive responsive-steward analysis.
    #[arg(long, default_value = DEFAULT_CODEX_BIN)]
    codex_bin: PathBuf,

    /// Codex model used for responsive-steward analysis.
    #[arg(long, default_value = DEFAULT_CODEX_MODEL)]
    codex_model: String,

    /// Codex reasoning effort used for responsive-steward analysis.
    #[arg(
        long,
        default_value = DEFAULT_CODEX_REASONING_EFFORT,
        value_parser = ["low", "medium", "high", "xhigh"]
    )]
    codex_reasoning_effort: String,

    /// Emit aggregated evidence and prompts without invoking Codex.
    #[arg(long, default_value_t = false)]
    write_evidence_only: bool,

    /// Rewrite LLM candidate records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct InspectGithubOwnerProfilesArgs {
    /// Directory containing stage-08 owner responsiveness records.
    #[arg(long, default_value = DEFAULT_LLM_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Directory where per-owner GitHub profile records should be written.
    #[arg(long, default_value = DEFAULT_GITHUB_OWNER_PROFILE_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// GitHub CLI binary to use for owner profile requests.
    #[arg(long, default_value = DEFAULT_GH_BIN)]
    gh_bin: PathBuf,

    /// Maximum number of remaining owners to inspect during this run.
    #[arg(long)]
    max_owners: Option<usize>,

    /// Rewrite owner profile records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct InspectGithubRepositoriesArgs {
    /// Directory containing GitHub records that still need live inspection.
    #[arg(long, default_value = DEFAULT_KNOWN_RESPONSIVE_STEWARD_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Directory where per-repository GitHub inspection records should be written.
    #[arg(long, default_value = DEFAULT_GITHUB_REPOSITORY_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// GitHub CLI binary to use for API requests.
    #[arg(long, default_value = DEFAULT_GH_BIN)]
    gh_bin: PathBuf,

    /// Maximum number of repositories to inspect during this run.
    #[arg(long)]
    max_repos: Option<usize>,

    /// Rewrite repository inspection records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Args, Debug)]
struct InferInstitutionalHomesArgs {
    /// Directory containing per-repository GitHub inspection records.
    #[arg(long, default_value = DEFAULT_GITHUB_REPOSITORY_OUTPUT_DIR)]
    input_dir: PathBuf,

    /// Directory where inferred institutional-home records should be written.
    #[arg(long, default_value = DEFAULT_INSTITUTIONAL_HOME_OUTPUT_DIR)]
    output_dir: PathBuf,

    /// Rewrite inferred institutional-home records even when they already exist.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}
