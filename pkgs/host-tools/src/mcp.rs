use anyhow::{Context, Result, ensure};
use std::{ffi::OsString, fs, os::unix::process::CommandExt, path::Path, process::Command};

pub fn with_credential(file: &Path, variable: &str, argv: &[OsString]) -> Result<()> {
    let value = fs::read_to_string(file)
        .with_context(|| format!("Read MCP credential at {}", file.display()))?;
    let value = value.trim_end_matches(['\r', '\n']);
    ensure!(
        !value.is_empty() && !value.contains(['\r', '\n', '\0']),
        "Expected a single nonempty MCP credential in {}",
        file.display()
    );
    let (program, args) = argv.split_first().context("Missing MCP command")?;
    Err(Command::new(program).args(args).env(variable, value).exec())
        .with_context(|| format!("Start MCP command {program:?}"))
}
