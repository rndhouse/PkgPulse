use serde::{Deserialize, Serialize};

/// One checked-in raw input specification from `pipeline/inputs.json`.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct RawInputSpec {
    /// Stable input namespace used under `pipeline/steps/`.
    pub(crate) input_name: String,
    /// Remote archive URL fetched for this input.
    pub(crate) url: String,
    /// Filename used for the downloaded compressed archive.
    pub(crate) archive_file: String,
    /// Filename used for the extracted plain Packages file.
    pub(crate) extracted_file: String,
    /// Expected SHA-256 digest for the downloaded archive when pinned.
    pub(crate) archive_sha256: Option<String>,
}

/// Stage-2 per-package JSON artifact parsed from one Debian control stanza.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct PackageRecord {
    /// Stable package identifier in `name@version` form.
    pub(crate) package_id: String,
    /// Homepage URL copied from the package metadata when present.
    pub(crate) homepage: Option<String>,
    /// Maintainer field copied from the package metadata when present.
    pub(crate) maintainer: Option<String>,
    /// Original-Maintainer field copied from the package metadata when present.
    pub(crate) original_maintainer: Option<String>,
    /// SHA256 field copied from the package metadata when present.
    pub(crate) sha256: Option<String>,
    /// Raw stanza text preserved for reproducible downstream parsing.
    pub(crate) raw_entry: String,
}

/// Classification of a normalized GitHub homepage URL shape.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GithubUrlKind {
    Repo,
    Owner,
    PagesProject,
    PagesRoot,
    LegacyPagesProject,
    LegacyPagesRoot,
    LegacyWiki,
}

impl GithubUrlKind {
    /// Return the stable string label emitted in stage summaries.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Owner => "owner",
            Self::PagesProject => "pages_project",
            Self::PagesRoot => "pages_root",
            Self::LegacyPagesProject => "legacy_pages_project",
            Self::LegacyPagesRoot => "legacy_pages_root",
            Self::LegacyWiki => "legacy_wiki",
        }
    }
}

/// Stage-4 normalized GitHub homepage record keyed by package id.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct NormalizedGithubHomepageRecord {
    /// Stable package identifier in `name@version` form.
    pub(crate) package_id: String,
    /// Input namespace that produced this package record.
    pub(crate) input_name: String,
    /// Original homepage URL from the stage-2 package record.
    pub(crate) homepage: String,
    /// Normalized GitHub owner or repository URL.
    pub(crate) normalized_github_url: String,
    /// Canonical repository URL when the homepage maps to `owner/repo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) canonical_repo_url: Option<String>,
    /// Canonical `owner/repo` slug when the homepage maps to a repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) canonical_repo_slug: Option<String>,
    /// GitHub URL shape classification used for reporting.
    pub(crate) url_kind: GithubUrlKind,
    /// Legacy URL marker emitted only when the homepage shape is stale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stale: Option<bool>,
}
