//! `agora-research parity|ledger|live-contract --input <sealed.tsv> --output <new path>`
//! `agora-research usdt-flow --supply <json> --prices <klines> [options]`

use agora_research::{contract, ledger, parity, usdt, Result, FROZEN_SHA256};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str =
    "usage: agora-research parity|ledger|live-contract --input <sealed.tsv> --output <new path>\n\
     agora-research usdt-flow --supply <json> --prices <klines> [--days N] [--buy PCT] [--sell PCT] \
     [--from DATE] [--to DATE] [--split DATE] [--cost FRACTION] [--lag DAYS] \
     [--stop PCT] [--trend DAYS]";

/// `usdt-flow` prints its report and writes nothing.
fn usdt_flow(args: &[String]) -> Result<String> {
    let mut options = std::collections::BTreeMap::new();
    for pair in args.chunks(2) {
        let [name, value] = pair else {
            return Err(USAGE.into());
        };
        options.insert(name.as_str(), value.as_str());
    }
    let mut take = |name: &str| options.remove(name);
    fn parsed<T: std::str::FromStr>(value: Option<&str>, default: T) -> Result<T> {
        value.map_or(Ok(default), |text| {
            text.parse()
                .map_err(|_| format!("unreadable value: {text}"))
        })
    }
    let read = |path: Option<&str>| -> Result<String> {
        let path = path.ok_or(USAGE)?;
        std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))
    };
    let supply = usdt::parse_supply(&read(take("--supply"))?)?;
    let closes = usdt::parse_closes(&read(take("--prices"))?)?;
    let data = usdt::Data::new(supply, closes)?;
    let (first, last) = data.span();
    let rule = usdt::Rule {
        days: parsed(take("--days"), 30)?,
        buy: parsed(take("--buy"), 0.0)?,
        sell: parsed(take("--sell"), 0.0)?,
        cost: parsed(take("--cost"), 0.0015)?,
        lag: parsed(take("--lag"), 0)?,
        stop: parsed(take("--stop"), 0.0)?,
        trend: parsed(take("--trend"), 0)?,
    };
    let from = parsed(take("--from"), first)?;
    let to = parsed(take("--to"), last)?;
    let split = parsed(take("--split"), agora_research::date(2023, 1, 1).date())?;
    if !options.is_empty() || rule.days < 1 || from >= to {
        return Err(USAGE.into());
    }
    Ok(usdt::report(&data, rule, from, to, split))
}

fn pretty(value: &Value) -> String {
    format!("{value:#}\n")
}

/// Returns false when the run finished but its checkpoints did not match.
fn run(command: &str, input: &Path, output: &Path) -> Result<bool> {
    if output.exists() {
        return Err(format!("OUTPUT_SEAL_REJECT: {}", output.display()));
    }
    let bytes = std::fs::read(input).map_err(|_| "DATA_REJECT: input file missing")?;
    let bars = agora_research::load_frozen(&bytes)?;
    let directory = |path: &Path| std::fs::create_dir_all(path).map_err(|error| error.to_string());
    if let Some(parent) = output.parent().filter(|_| command != "ledger") {
        directory(parent)?;
    }
    let (report, passed, target) = match command {
        "parity" => {
            agora_research::check_sequence(&bars, agora_research::date(2025, 1, 1))?;
            let name = input
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (report, passed) = parity::report(
                &bars,
                &agora_research::frozen_windows(),
                &name,
                FROZEN_SHA256,
            )?;
            (report, passed, output.to_path_buf())
        }
        "ledger" => {
            agora_research::check_sequence(&bars, agora_research::date(2025, 1, 1))?;
            directory(output)?;
            let (report, passed) = ledger::report(
                &bars,
                &agora_research::frozen_windows(),
                FROZEN_SHA256,
                output,
            )?;
            (report, passed, output.join("result.json"))
        }
        "live-contract" => {
            contract::check_frozen_span(&bars)?;
            let report = contract::report(&bars, &contract::frozen_windows(), FROZEN_SHA256)?;
            (report, true, output.to_path_buf())
        }
        _ => return Err(USAGE.into()),
    };
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .and_then(|mut file| file.write_all(pretty(&report).as_bytes()))
        .map_err(|error| format!("cannot create {}: {error}", target.display()))?;
    println!(
        "{}",
        serde_json::json!({ "status": report["status"], "output": target.display().to_string() })
    );
    Ok(passed)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|command| command == "usdt-flow") {
        return match usdt_flow(&args[1..]) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::from(2)
            }
        };
    }
    let parsed = match args.as_slice() {
        [command, i, input, o, output] if i == "--input" && o == "--output" => {
            Ok((command.clone(), PathBuf::from(input), PathBuf::from(output)))
        }
        _ => Err(USAGE.to_string()),
    };
    match parsed.and_then(|(command, input, output)| run(&command, &input, &output)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(error) => {
            eprintln!(
                "{}",
                serde_json::json!({ "status": "RUST_RESEARCH_ERROR", "detail": error })
            );
            ExitCode::from(2)
        }
    }
}
