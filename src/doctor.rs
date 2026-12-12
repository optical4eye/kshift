use std::env;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::certificates::Status;
use crate::config::Settings;
use crate::kubeconfig::Sources;
use crate::session::original_sources;

pub fn doctor(output: &mut impl Write) -> io::Result<ExitCode> {
    let settings = Settings::load()?;
    let paths = original_sources(|| settings.discover())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs() as i64;
    check_sources(output, &paths, now)
}

fn check_sources(output: &mut impl Write, paths: &OsStr, now: i64) -> io::Result<ExitCode> {
    let mut files = 0;
    let mut contexts = 0;
    let mut errors = 0;
    let mut warnings = 0;

    writeln!(output, "✓ Settings loaded")?;
    for path in env::split_paths(paths) {
        files += 1;
        writeln!(output, "\n{path:?}")?;
        let source = match Sources::load(path.as_os_str()) {
            Ok(source) => source,
            Err(error) => {
                errors += 1;
                writeln!(output, "  ✗ {error}")?;
                continue;
            }
        };
        let entries = source.contexts();
        if entries.is_empty() {
            warnings += 1;
            writeln!(output, "  ⚠ No contexts")?;
        }
        for entry in entries {
            contexts += 1;
            let id = entry.id;
            let name = &id.name;
            let checked = source.resolve(&id).and_then(|resolved| {
                resolved.isolated_config(&id)?;
                Ok(resolved.certificates(&path, now))
            });
            let certificates = match checked {
                Ok(certificates) => certificates,
                Err(error) => {
                    errors += 1;
                    writeln!(output, "  ✗ {name:?} — {error}")?;
                    continue;
                }
            };
            let labels = ["Cluster CA", "OIDC CA", "Client certificate"];
            let previous = warnings;
            for (label, status) in labels.into_iter().zip(certificates) {
                let message = match status {
                    Status::Valid(_) | Status::NotConfigured | Status::UnsupportedExec => continue,
                    Status::Unknown => "could not be inspected",
                    Status::NotYetValid => "is not yet valid",
                    Status::Expired(_) => "has expired",
                    Status::ExpiresSoon(_) => "expires within 30 days",
                };
                warnings += 1;
                writeln!(output, "  ⚠ {name:?} — {label} {message}")?;
            }
            if warnings == previous {
                writeln!(output, "  ✓ {name:?}")?;
            }
        }
    }

    writeln!(
        output,
        "\nSources: {files}  Contexts: {contexts}  Errors: {errors}  Warnings: {warnings}"
    )?;
    Ok(if errors > 0 {
        ExitCode::FAILURE
    } else if warnings > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certificates::SECONDS_PER_DAY;

    #[test]
    fn certificate_date_warnings_set_exit_code_two() {
        const EXPIRES: i64 = 1_828_022_169;
        const DAY: i64 = SECONDS_PER_DAY as i64;
        let source = OsStr::new("tests/fixtures/a.yaml");
        for (now, message) in [
            (EXPIRES - 400 * DAY, "is not yet valid"),
            (EXPIRES - 30 * DAY, "expires within 30 days"),
            (EXPIRES, "has expired"),
        ] {
            let mut output = Vec::new();
            let code = check_sources(&mut output, source, now).unwrap();
            let report = String::from_utf8(output).unwrap();
            assert_eq!(code, ExitCode::from(2), "{report}");
            let warning = format!("  ⚠ \"dev\" — Cluster CA {message}");
            assert!(report.lines().any(|line| line == warning), "{report}");
            assert!(report.contains("Errors: 0  Warnings: 1"), "{report}");
        }
    }
}
