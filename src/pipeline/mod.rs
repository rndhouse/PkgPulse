#[path = "03_analyze_homepage_domains.rs"]
/// Stage 03 summarizes homepage domain distribution.
pub(crate) mod analyze_homepage_domains;
#[path = "08_analyze_responsive_stewards.rs"]
/// Stage 08 asks an LLM to classify unresolved owners as responsive stewards.
pub(crate) mod analyze_responsive_stewards;
/// Non-stage command handlers that validate local prerequisites.
pub(crate) mod check_prerequisites;
#[path = "05_classify_known_responsive_stewards.rs"]
/// Stage 05 classifies GitHub package links against a checked-in responsive-steward registry.
pub(crate) mod classify_known_responsive_stewards;
/// Shared filesystem and serialization helpers used across pipeline stages.
pub(crate) mod common;
#[path = "01_extract_raw_inputs.rs"]
/// Stage 01 extracts raw package archives into plain Packages files.
pub(crate) mod extract_raw_inputs;
#[path = "00_fetch_raw_inputs.rs"]
/// Stage 00 writes raw compressed package archives.
pub(crate) mod fetch_raw_inputs;
#[path = "07_infer_institutional_homes.rs"]
/// Stage 07 infers likely institutional homes from inspected GitHub repositories.
pub(crate) mod infer_institutional_homes;
#[path = "02_ingest_packages.rs"]
/// Stage 02 parses plain Packages files into per-package JSON artifacts.
pub(crate) mod ingest_packages;
#[path = "09_inspect_github_owner_profiles.rs"]
/// Stage 09 inspects remaining GitHub owners and captures owner-level profile signals.
pub(crate) mod inspect_github_owner_profiles;
#[path = "06_inspect_github_repositories.rs"]
/// Stage 06 inspects canonical GitHub repositories with the GitHub CLI.
pub(crate) mod inspect_github_repositories;
#[path = "04_normalize_github_homepages.rs"]
/// Stage 04 normalizes GitHub homepage URLs into canonical GitHub references.
pub(crate) mod normalize_github_homepages;
/// Pipeline entrypoint that runs the current active funnel end to end.
pub(crate) mod run_pipeline;
/// Cross-stage record schemas written between pipeline steps.
pub(crate) mod schema;
