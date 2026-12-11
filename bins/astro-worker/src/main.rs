//! `astro-worker run <job.json>`: run one job and report progress as JSON lines on stdout.
//!
//! Writing `cancel` to stdin, or closing it (the parent went away), stops the job at the next
//! checkpoint. Diagnostics go to stderr, which `astrod` saves as the job log.

use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_pipeline::job::{JobSpec, WorkerMessage};

fn emit(msg: &WorkerMessage) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", msg.to_line());
    let _ = out.flush();
}

fn run(spec: JobSpec, cancel: &AtomicBool) -> Result<serde_json::Value, String> {
    match spec {
        JobSpec::Stack { plan } => {
            let res = astro_pipeline::run(&plan, &|p| emit(&WorkerMessage::Progress(p)), cancel)
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_value(res).expect("serializable"))
        }
        JobSpec::Render { recipe, inputs, output } => {
            astro_pipeline::render::run(&recipe, &inputs, &output, &|p| emit(&WorkerMessage::Progress(p)), cancel)
                .map_err(|e| e.to_string())
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 || args[1] != "run" {
        eprintln!("usage: astro-worker run <job.json>");
        std::process::exit(2);
    }
    let spec: JobSpec = match std::fs::read(Path::new(&args[2]))
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(s) => s,
        Err(e) => {
            emit(&WorkerMessage::Failed { error: format!("reading job {}: {e}", args[2]) });
            std::process::exit(1);
        }
    };

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(l) if l.trim() == "cancel" => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            // A cancel line or EOF (parent closed the pipe) both stop the job.
            cancel.store(true, Ordering::Relaxed);
        });
    }

    emit(&WorkerMessage::Started { label: spec.label() });
    let outcome = run(spec, &cancel);
    match outcome {
        Ok(result) => emit(&WorkerMessage::Done { result }),
        Err(_) if cancel.load(Ordering::Relaxed) => emit(&WorkerMessage::Cancelled),
        Err(error) => {
            eprintln!("job failed: {error}");
            emit(&WorkerMessage::Failed { error });
            std::process::exit(1);
        }
    }
}
