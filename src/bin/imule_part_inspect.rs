//! Inspect stopped iMule downloads without starting the service or writing files.
use rust_mule::download::legacy::recover_part;
use std::{env, path::Path, process::ExitCode};

fn main() -> ExitCode {
    let mut paths = env::args_os().skip(1).peekable();
    let usage = "Usage: imule_part_inspect <NNN.part.met[.bak]> ...\nRead-only. Inspect copies from a stopped client. Output is JSON Lines.";
    if paths.peek().is_none() {
        eprintln!("{usage}");
        return ExitCode::FAILURE;
    }
    if paths.peek().is_some_and(|p| p == "--help" || p == "-h") {
        println!("{usage}");
        return ExitCode::SUCCESS;
    }
    let mut status = ExitCode::SUCCESS;
    for arg in paths {
        let path = Path::new(&arg);
        let result = match recover_part(path) {
            Ok(r) => serde_json::json!({
                "path": path.to_string_lossy(),
                "source": r.source,
                "other_copy": r.other_copy,
                "expected_bytes": r.record.file_size(),
                "payload_bytes": r.payload_len,
                "excess_bytes": r.excess_bytes(),
                "available_bytes": r.available_bytes(),
                "missing_ranges": r.record.missing_ranges(),
                "verification": r.verification,
                "complete_and_verified": r.complete_and_verified()
            }),
            Err(e) => {
                status = ExitCode::FAILURE;
                serde_json::json!({"path":path.to_string_lossy(), "error":e.to_string()})
            }
        };
        println!("{result}");
    }
    status
}
