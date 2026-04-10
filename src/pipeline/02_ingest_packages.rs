use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::BufRead;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::pipeline::common::{open_reader, write_input_scoped_json};
use crate::pipeline::schema::PackageRecord;

/// Parse a plain Debian Packages file into per-package JSON artifacts.
pub(crate) fn run(
    input: &Path,
    input_name: Option<&str>,
    output_dir: &Path,
    overwrite: bool,
) -> Result<()> {
    let input_name = input_name
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| derive_input_name(input));
    let mut reader = ControlStanzaReader::new(open_reader(input)?);

    let mut parsed = 0usize;
    let mut written = 0usize;
    let mut skipped = 0usize;

    while let Some(stanza) = reader.next_stanza()? {
        parsed += 1;
        let record = PackageRecord::from_stanza(stanza)
            .with_context(|| format!("failed to build package JSON from stanza {}", parsed))?;

        if write_input_scoped_json(
            output_dir,
            &input_name,
            &record.package_id,
            &record,
            overwrite,
        )? {
            written += 1;
        } else {
            skipped += 1;
        }
    }

    println!(
        "input_name={input_name} parsed={parsed} written={written} skipped={skipped} output_dir={}",
        output_dir.display()
    );

    Ok(())
}

fn derive_input_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("packages");
    file_name
        .strip_suffix(".gz")
        .unwrap_or(file_name)
        .to_owned()
}

#[derive(Debug)]
struct ControlStanza {
    fields: BTreeMap<String, String>,
    raw_entry: String,
}

impl ControlStanza {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

struct ControlStanzaReader<R: BufRead> {
    reader: R,
    finished: bool,
}

impl<R: BufRead> ControlStanzaReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            finished: false,
        }
    }

    fn next_stanza(&mut self) -> Result<Option<ControlStanza>> {
        if self.finished {
            return Ok(None);
        }

        let mut fields = BTreeMap::new();
        let mut raw_lines = Vec::new();
        let mut current_key: Option<String> = None;
        let mut current_value = String::new();

        loop {
            let mut line = String::new();
            let bytes_read = self.reader.read_line(&mut line)?;

            if bytes_read == 0 {
                self.finished = true;
                flush_field(&mut current_key, &mut current_value, &mut fields);

                if raw_lines.is_empty() && fields.is_empty() {
                    return Ok(None);
                }

                break;
            }

            let line = trim_line_ending(&line);

            if line.is_empty() {
                flush_field(&mut current_key, &mut current_value, &mut fields);

                if raw_lines.is_empty() && fields.is_empty() {
                    continue;
                }

                break;
            }

            raw_lines.push(line.to_owned());

            if line.starts_with(' ') || line.starts_with('\t') {
                if current_key.is_none() {
                    bail!("encountered continuation line before any field");
                }

                current_value.push('\n');
                current_value.push_str(line.trim_start_matches([' ', '\t']));
                continue;
            }

            flush_field(&mut current_key, &mut current_value, &mut fields);

            let (key, value) = line
                .split_once(':')
                .context("encountered field without ':' separator")?;
            current_key = Some(key.to_owned());
            current_value = value.trim_start().to_owned();
        }

        Ok(Some(ControlStanza {
            fields,
            raw_entry: raw_lines.join("\n"),
        }))
    }
}

impl PackageRecord {
    fn from_stanza(stanza: ControlStanza) -> Result<Self> {
        let package = stanza.field("Package").context("missing Package field")?;
        let version = stanza.field("Version").context("missing Version field")?;

        Ok(Self {
            package_id: format!("{package}@{version}"),
            homepage: stanza.field("Homepage").map(ToOwned::to_owned),
            maintainer: stanza.field("Maintainer").map(ToOwned::to_owned),
            original_maintainer: stanza.field("Original-Maintainer").map(ToOwned::to_owned),
            sha256: stanza.field("SHA256").map(ToOwned::to_owned),
            raw_entry: stanza.raw_entry,
        })
    }
}

fn trim_line_ending(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

fn flush_field(
    current_key: &mut Option<String>,
    current_value: &mut String,
    fields: &mut BTreeMap<String, String>,
) {
    if let Some(key) = current_key.take() {
        fields.insert(key, std::mem::take(current_value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use tempfile::tempdir;

    #[test]
    fn parses_selected_fields_and_preserves_raw_entry() {
        let input = "\
Package: accountsservice
Version: 22.07.5-2ubuntu1
Maintainer: Ubuntu Developers <ubuntu-devel-discuss@lists.ubuntu.com>
Original-Maintainer: Debian freedesktop.org maintainers <pkg-freedesktop-maintainers@lists.alioth.debian.org>
Homepage: https://www.freedesktop.org/wiki/Software/AccountsService/
SHA256: d5c81dfde47811982c5f3c81c98cf4074d367f7a8f20c8e0aa55a5630ef6f920
Description: query and manipulate user account information
 continuation text

";

        let mut reader = ControlStanzaReader::new(Cursor::new(input));
        let stanza = reader.next_stanza().unwrap().unwrap();
        let record = PackageRecord::from_stanza(stanza).unwrap();

        assert_eq!(record.package_id, "accountsservice@22.07.5-2ubuntu1");
        assert_eq!(
            record.homepage.as_deref(),
            Some("https://www.freedesktop.org/wiki/Software/AccountsService/")
        );
        assert_eq!(
            record.original_maintainer.as_deref(),
            Some(
                "Debian freedesktop.org maintainers <pkg-freedesktop-maintainers@lists.alioth.debian.org>"
            )
        );
        assert_eq!(
            record.sha256.as_deref(),
            Some("d5c81dfde47811982c5f3c81c98cf4074d367f7a8f20c8e0aa55a5630ef6f920")
        );
        assert!(record.raw_entry.contains(" continuation text"));
        assert!(reader.next_stanza().unwrap().is_none());
    }

    #[test]
    fn writes_under_input_namespace_and_skips_existing_files() {
        let temp_dir = tempdir().unwrap();
        let record = PackageRecord {
            package_id: "accountsservice@22.07.5-2ubuntu1".to_owned(),
            homepage: Some("https://www.freedesktop.org/wiki/Software/AccountsService/".to_owned()),
            maintainer: Some(
                "Ubuntu Developers <ubuntu-devel-discuss@lists.ubuntu.com>".to_owned(),
            ),
            original_maintainer: None,
            sha256: None,
            raw_entry: "Package: accountsservice\nVersion: 22.07.5-2ubuntu1".to_owned(),
        };

        let first = write_input_scoped_json(
            temp_dir.path(),
            "ubuntu-jammy",
            &record.package_id,
            &record,
            false,
        )
        .unwrap();
        let second = write_input_scoped_json(
            temp_dir.path(),
            "ubuntu-jammy",
            &record.package_id,
            &record,
            false,
        )
        .unwrap();

        let output_path = temp_dir
            .path()
            .join("ubuntu-jammy")
            .join("accountsservice@22.07.5-2ubuntu1.json");

        assert!(first);
        assert!(!second);
        assert!(output_path.exists());
    }
}
