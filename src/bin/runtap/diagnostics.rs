use clap::{Args, Subcommand};
use runtap::{
    diagnostics::Diagnostics,
    service::{Profile, Result},
};

#[derive(Subcommand)]
pub enum Command {
    /// Check the Activity store and installed app databases
    Health,
    /// List recent traces, newest first
    Traces {
        #[arg(long)]
        app: Option<String>,
        /// Full run reference or 32-character OTLP trace ID
        #[arg(long)]
        reference: Option<String>,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=168))]
        hours: u16,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Inspect one trace and its capability spans by its full run reference
    Trace { reference: String },
    /// List retained HTTP request spans by route, optionally for one trace
    Requests(RetainedFilters),
    /// List retained request warnings and tool completion events
    Logs(RetainedFilters),
}

#[derive(Args)]
pub struct RetainedFilters {
    /// Exact 32-character trace ID
    #[arg(long)]
    reference: Option<String>,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=168))]
    hours: u16,
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
    limit: u32,
}

pub fn run(profile: &Profile, command: Command) -> Result<()> {
    let mut diagnostics = Diagnostics::open(profile)?;
    let output = match command {
        Command::Health => {
            profile.check_app_stores()?;
            serde_json::to_string_pretty(&diagnostics.health()?)?
        }
        Command::Traces {
            app,
            reference,
            hours,
            limit,
        } => serde_json::to_string_pretty(&diagnostics.traces(app, reference, hours, limit)?)?,
        Command::Trace { reference } => {
            serde_json::to_string_pretty(&diagnostics.trace(&reference)?)?
        }
        Command::Requests(filters) => serde_json::to_string_pretty(&diagnostics.requests(
            filters.reference,
            filters.hours,
            filters.limit,
        )?)?,
        Command::Logs(filters) => serde_json::to_string_pretty(&diagnostics.logs(
            filters.reference,
            filters.hours,
            filters.limit,
        )?)?,
    };
    println!("{output}");
    Ok(())
}
