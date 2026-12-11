mod adapter;
mod cli;
mod dashboard;
mod http;
mod telemetry;

use std::process::ExitCode;

use ccusage_cli::Command;
use ccusage_core::{Result, pricing};

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "musl")))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn install_embedded_snapshots() {
    pricing::set_embedded_snapshots(pricing::EmbeddedSnapshots {
        litellm_sources: ccusage_pricing_snapshots::LITELLM_SOURCES,
        models_dev_catalog_rules: ccusage_pricing_snapshots::MODELS_DEV_CATALOG_RULES,
        pricing_table: ccusage_pricing_snapshots::PRICING_TABLE,
        models_dev_table: ccusage_pricing_snapshots::MODELS_DEV_TABLE,
    });
}

fn main() -> Result<ExitCode> {
    if telemetry::run_sender() {
        return Ok(ExitCode::SUCCESS);
    }
    install_embedded_snapshots();
    pricing::set_json_fetcher(http::fetch_json);
    // Fork addition. It stays outside the shared parser so upstream merges stay clean.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.first().is_some_and(|arg| arg == "dashboard") {
        dashboard::run(&args[1..])?;
        return Ok(ExitCode::SUCCESS);
    }
    let command = match cli::parse() {
        Ok(Some(command)) => command,
        Ok(None) => return Ok(ExitCode::SUCCESS),
        Err(status) => return Ok(status),
    };
    telemetry::start(Some(&command));
    let result = match command {
        Command::All(args) => adapter::all::run(args),
        Command::Claude { report, project } => {
            adapter::claude::run_report(report, project.as_deref())
        }
        Command::Statusline(args) => adapter::claude::run_statusline(args),
        Command::Agent(agent, args) => adapter::all::runner(agent, args),
        Command::Telemetry(action) => telemetry::run(action),
    };
    result?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    #[test]
    fn compiled_version_matches_release_package() {
        let package =
            serde_json::from_str::<serde_json::Value>(include_str!("../../../../package.json"))
                .unwrap();

        assert_eq!(
            env!("CCUSAGE_VERSION"),
            package["version"].as_str().unwrap()
        );
    }
}
