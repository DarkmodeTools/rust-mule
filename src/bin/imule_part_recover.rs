//! Copy stopped downloads into a fresh working directory, or recheck a prior copy.
use rust_mule::download::legacy::LegacyWorkspace;
use std::{env, io, path::PathBuf};

const USAGE: &str = "Usage:
  imule_part_recover stage <new-directory> <NNN.part.met[.bak]> ...
  imule_part_recover repair <staged-directory>
Keep both clients stopped. Use a new directory outside the source directory.";

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Recovery failed: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let action = args.next().ok_or_else(usage)?;
    if action == "--help" || action == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let dir = PathBuf::from(args.next().ok_or_else(usage)?);
    let sources: Vec<_> = args.map(PathBuf::from).collect();
    if action == "stage" && !sources.is_empty() {
        let workspace = LegacyWorkspace::stage(&dir, &sources)?;
        println!(
            "{}",
            serde_json::json!({"staged":workspace.slots().collect::<Vec<_>>() })
        );
    } else if action == "repair" && sources.is_empty() {
        let mut workspace = LegacyWorkspace::open(&dir)?;
        let slots: Vec<_> = workspace.slots().map(String::from).collect();
        for slot in slots {
            let result = workspace
                .repair(&slot)
                .map_err(|e| io::Error::new(e.kind(), format!("slot {slot}: {e}")))?;
            println!(
                "{}",
                serde_json::json!({
                    "slot":slot,
                    "source":result.source,
                    "available_bytes":result.available_bytes(),
                    "missing_ranges":result.record.missing_ranges(),
                    "verification":result.verification,
                    "complete_and_verified":result.complete_and_verified(),
                })
            );
        }
    } else {
        return Err(usage());
    }
    Ok(())
}
