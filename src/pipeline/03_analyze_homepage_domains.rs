use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::pipeline::common::{normalize_url_host, write_json_atomic};
use crate::pipeline::schema::PackageRecord;

/// Analyze homepage host distribution across stage-2 package JSON files.
pub(crate) fn run(input_dir: &Path, output_path: &Path) -> Result<()> {
    let mut total_package_records = 0usize;
    let mut records_with_homepage = 0usize;
    let mut missing_homepage_records = 0usize;
    let mut invalid_homepage_records = 0usize;
    let mut host_counts = BTreeMap::<String, usize>::new();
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
        let mut input_with_homepage = 0usize;
        let mut input_missing = 0usize;
        let mut input_invalid = 0usize;
        let mut input_host_counts = BTreeMap::<String, usize>::new();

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

            input_total += 1;
            total_package_records += 1;

            match record.homepage.as_deref().map(str::trim) {
                Some("") | None => {
                    input_missing += 1;
                    missing_homepage_records += 1;
                }
                Some(homepage) => match normalize_homepage_host(homepage) {
                    Some(host) => {
                        input_with_homepage += 1;
                        records_with_homepage += 1;
                        *input_host_counts.entry(host.clone()).or_insert(0) += 1;
                        *host_counts.entry(host).or_insert(0) += 1;
                    }
                    None => {
                        input_invalid += 1;
                        invalid_homepage_records += 1;
                    }
                },
            }
        }

        input_summaries.push(InputHomepageSummary {
            input_name,
            total_package_records: input_total,
            records_with_homepage: input_with_homepage,
            missing_homepage_records: input_missing,
            invalid_homepage_records: input_invalid,
            unique_hosts: input_host_counts.len(),
            top_hosts: sorted_host_counts(&input_host_counts, 20),
        });
    }

    input_summaries.sort_by(|left, right| left.input_name.cmp(&right.input_name));
    let host_counts_sorted = sorted_host_counts(&host_counts, usize::MAX);
    let analysis = HomepageDomainAnalysis {
        analyzed_input_dir: input_dir.display().to_string(),
        total_package_records,
        records_with_homepage,
        missing_homepage_records,
        invalid_homepage_records,
        unique_hosts: host_counts.len(),
        top_hosts: host_counts_sorted.iter().take(50).cloned().collect(),
        host_counts: host_counts_sorted,
        input_summaries,
    };

    write_json_atomic(output_path, &analysis)?;

    println!(
        "total_package_records={} records_with_homepage={} missing_homepage_records={} invalid_homepage_records={} unique_hosts={} output_path={}",
        analysis.total_package_records,
        analysis.records_with_homepage,
        analysis.missing_homepage_records,
        analysis.invalid_homepage_records,
        analysis.unique_hosts,
        output_path.display()
    );

    for item in analysis.top_hosts.iter().take(10) {
        println!(
            "top_host host={} package_count={}",
            item.host, item.package_count
        );
    }

    Ok(())
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct HomepageDomainAnalysis {
    analyzed_input_dir: String,
    total_package_records: usize,
    records_with_homepage: usize,
    missing_homepage_records: usize,
    invalid_homepage_records: usize,
    unique_hosts: usize,
    top_hosts: Vec<HomepageHostCount>,
    host_counts: Vec<HomepageHostCount>,
    input_summaries: Vec<InputHomepageSummary>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct HomepageHostCount {
    host: String,
    package_count: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct InputHomepageSummary {
    input_name: String,
    total_package_records: usize,
    records_with_homepage: usize,
    missing_homepage_records: usize,
    invalid_homepage_records: usize,
    unique_hosts: usize,
    top_hosts: Vec<HomepageHostCount>,
}

fn normalize_homepage_host(homepage: &str) -> Option<String> {
    normalize_url_host(homepage)
}

fn sorted_host_counts(counts: &BTreeMap<String, usize>, limit: usize) -> Vec<HomepageHostCount> {
    let mut items: Vec<_> = counts
        .iter()
        .map(|(host, package_count)| HomepageHostCount {
            host: host.clone(),
            package_count: *package_count,
        })
        .collect();

    items.sort_by(|left, right| {
        right
            .package_count
            .cmp(&left.package_count)
            .then_with(|| left.host.cmp(&right.host))
    });

    if items.len() > limit {
        items.truncate(limit);
    }

    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_homepage_host_from_common_url_shapes() {
        assert_eq!(
            normalize_homepage_host("https://GitHub.com/owner/repo"),
            Some("github.com".to_owned())
        );
        assert_eq!(
            normalize_homepage_host("https://user@example.com:8443/path"),
            Some("example.com".to_owned())
        );
        assert_eq!(
            normalize_homepage_host("http://sourceforge.net/projects/acpid2/"),
            Some("sourceforge.net".to_owned())
        );
        assert_eq!(normalize_homepage_host(""), None);
        assert_eq!(normalize_homepage_host("https:///broken"), None);
    }
}
