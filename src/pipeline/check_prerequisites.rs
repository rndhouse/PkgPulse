use std::process::{Command, Stdio};

use anyhow::Result;

use crate::pipeline::common::ensure_tools_available;

/// Verify that the core local tools required by the pipeline are installed.
pub(crate) fn run() -> Result<()> {
    ensure_tools_available(&["curl", "gzip", "sha256sum"])?;
    println!("ok core_tools=curl,gzip,sha256sum");
    println!(
        "stage_tool stage=github_repository_inspection tool=gh available={}",
        tool_available("gh")
    );
    println!(
        "stage_tool stage=github_owner_profile_inspection tool=gh available={}",
        tool_available("gh")
    );
    println!(
        "stage_tool stage=responsive_steward_analysis tool=codex available={}",
        tool_available("codex")
    );
    Ok(())
}

fn tool_available(tool: &str) -> bool {
    matches!(
        Command::new(tool)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
        Ok(status) if status.success()
    )
}
