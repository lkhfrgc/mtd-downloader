use clap::{Parser, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ProgressMode {
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ConflictArg {
    Error,
    Overwrite,
    Rename,
    Skip,
}

#[derive(Parser, Debug)]
#[command(
    name = "mtd",
    version = mtd_core::VERSION,
    about = "Fast, safe, resumable HTTP downloads — Rust engine with CLI and desktop app",
    after_help = "Examples:\n  mtd https://example.com/model.bin -d D:\\Downloads -n 16 --adaptive\n  mtd --urls-file links.txt -d D:\\Downloads --jobs 3 --limit-rate 2M --json\n  mtd https://example.com/a.bin -d D:\\Downloads --dry-run --json\n\nExit codes: 0 ok, 2 usage, 3 network/IO, 4 verification, 5 target exists, 6 locked, 130 interrupted."
)]
pub struct Cli {
    /// One or more http(s) URLs. A single URL keeps single-file behavior.
    #[arg(value_name = "URL")]
    pub urls: Vec<String>,

    /// Read additional URLs from a UTF-8 text file (one per line, # comments).
    #[arg(long = "urls-file", value_name = "PATH", action = clap::ArgAction::Append)]
    pub urls_files: Vec<PathBuf>,

    /// Exact output path for one URL (a file, or an existing directory).
    #[arg(short = 'o', long = "output", value_name = "PATH", conflicts_with = "dir")]
    pub output: Option<PathBuf>,

    /// Destination directory; filenames are derived from the response. Default: current directory.
    #[arg(short = 'd', long = "dir", value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// Replace an existing final file and discard its partial state, then download fresh.
    #[arg(long)]
    pub overwrite: bool,

    /// What to do when the final file already exists.
    #[arg(long, value_enum, default_value_t = ConflictArg::Error)]
    pub conflict: ConflictArg,

    /// Delete partial files and state for one target, then exit. Never removes the final file.
    #[arg(long, conflicts_with = "dry_run")]
    pub clean: bool,

    /// Probe the server and print the transfer plan without writing anything.
    #[arg(long)]
    pub dry_run: bool,

    /// Parallel connections per URL (1..32).
    #[arg(short = 'n', long = "connections", default_value_t = 8,
          value_parser = clap::value_parser!(u32).range(1..=32))]
    pub connections: u32,

    /// Enable the throughput-driven adaptive segment scheduler (requires Range).
    #[arg(long)]
    pub adaptive: bool,

    /// Smallest initial segment; supports B, K, M, G and MiB style suffixes.
    #[arg(long = "min-chunk-size", default_value = "1MiB", value_name = "SIZE")]
    pub min_chunk_size: String,

    /// Force a single stream (for servers that mishandle concurrent Range requests).
    #[arg(long = "no-range")]
    pub no_range: bool,

    /// Network timeout in seconds (connect and read).
    #[arg(long, default_value_t = 30.0, value_name = "SECONDS")]
    pub timeout: f64,

    /// Retries per failed request or segment.
    #[arg(long, default_value_t = 5)]
    pub retries: u32,

    /// Custom request header, repeatable: -H "Cookie: a=b".
    #[arg(short = 'H', long = "header", value_name = "NAME: VALUE",
          allow_hyphen_values = true, action = clap::ArgAction::Append)]
    pub headers: Vec<String>,

    /// Override the browser-like default User-Agent.
    #[arg(long = "user-agent", value_name = "UA", allow_hyphen_values = true)]
    pub user_agent: Option<String>,

    /// Total bandwidth cap shared by this process, e.g. 500K, 2M, 0 = unlimited.
    #[arg(long = "limit-rate", default_value = "0", value_name = "RATE")]
    pub limit_rate: String,

    /// Convenience Referer header.
    #[arg(long, value_name = "URL")]
    pub referer: Option<String>,

    /// Explicitly disable TLS certificate verification. Prefer fixing TLS/proxy settings.
    #[arg(long)]
    pub insecure: bool,

    /// Optional HTTP proxy URL (also honours standard proxy environment variables).
    #[arg(long, value_name = "URL")]
    pub proxy: Option<String>,

    /// Expected final SHA-256 (64 hex characters).
    #[arg(long, value_name = "HEX")]
    pub sha256: Option<String>,

    /// Skip final SHA-256 computation.
    #[arg(long = "no-hash")]
    pub no_hash: bool,

    /// Disable target locking. Only for destinations you know are exclusive.
    #[arg(long = "no-lock")]
    pub no_lock: bool,

    /// Progress output: auto | always | never. Progress always goes to stderr.
    #[arg(long, value_enum, default_value_t = ProgressMode::Auto)]
    pub progress: ProgressMode,

    /// Print one machine-readable JSON object on stdout.
    #[arg(long)]
    pub json: bool,

    /// Suppress progress output; final result and JSON remain.
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Print more diagnostics on stderr (header values are never printed).
    #[arg(short = 'v', long)]
    pub verbose: bool,

    /// Number of URLs downloaded concurrently in a batch. Default 1 (sequential).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=16))]
    pub jobs: u32,

    /// Stop starting new URLs after the first failure; in-flight URLs finish.
    #[arg(long = "fail-fast")]
    pub fail_fast: bool,
}
