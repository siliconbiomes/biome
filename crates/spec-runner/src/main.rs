use anyhow::Result;
use clap::Parser;
use biome_spec_runner::run_path;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "spec-runner",
    version,
    about = "YAML Spec Testing Framework for Biome (zero Rust unit tests)"
)]
struct Args {
    #[arg(default_value = "specs")]
    path: PathBuf,

    #[arg(long, default_value = ".")]
    repo_root: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let summary = run_path(&args.path, &args.repo_root).await?;

    println!("\n==================================================");
    println!(
        "YAML Spec Results: {} file(s), {} passed, {} failed",
        summary.files, summary.passed, summary.failed
    );
    println!("==================================================");

    if summary.failed > 0 {
        eprintln!("\nFailures:");
        for f in &summary.failures {
            eprintln!("  - {}", f);
        }
        std::process::exit(1);
    }
    Ok(())
}
