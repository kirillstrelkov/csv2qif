use anyhow::Result;
use clap::{Parser, ValueEnum};
use csv2qif::{csv2qif_with_options, get_config, Input, Options};
use log::{debug, info};
use std::fs;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Path to input CSV file or directory
    input: PathBuf,

    /// Path to output QIF file
    output: PathBuf,

    /// Format to be used from config file
    #[arg(short, long)]
    format: String,

    /// Key in qif_aliases which is used as account name in QIF file
    #[arg(short, long)]
    account: String,

    /// Path to config file
    #[arg(short, long)]
    config: PathBuf,

    /// Deduplicate identical transactions (same date, amount, and description)
    #[arg(short = 'd', long)]
    dedup: bool,

    /// Log level (overrides RUST_LOG when explicitly specified; defaults to info)
    #[arg(short = 'l', long = "log-level", value_enum)]
    log_level: Option<LogLevel>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl From<LogLevel> for log::LevelFilter {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Error => log::LevelFilter::Error,
            LogLevel::Warn => log::LevelFilter::Warn,
            LogLevel::Info => log::LevelFilter::Info,
            LogLevel::Debug => log::LevelFilter::Debug,
            LogLevel::Trace => log::LevelFilter::Trace,
        }
    }
}

fn init_logger(level: Option<LogLevel>) {
    let mut builder = match level {
        Some(explicit) => {
            let mut b = env_logger::Builder::new();
            b.filter_level(explicit.into());
            b
        }
        None => env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")),
    };

    builder.target(env_logger::Target::Stderr).init();
}

fn main() -> Result<()> {
    let args = Args::parse();

    init_logger(args.log_level);

    debug!(
        "Processing data from '{}' with config '{}'",
        args.input.display(),
        args.config.display()
    );

    let input = Input::Path(args.input);
    let config = get_config(args.config.as_path())?;
    let options = Options { dedup: args.dedup };

    let qif_content = csv2qif_with_options(&input, &config, &args.format, &args.account, options)?;

    fs::write(&args.output, qif_content)?;
    info!("Output was created {}", args.output.display());
    Ok(())
}
