use clap::{
    Parser, Subcommand,
    error::{ContextKind, ErrorKind as ClapError},
};
use etl_performance::{
    config::{ErrorKind, Issue, Overrides, Resolved},
    doctor,
    environment::Environment,
    local,
    plan::{Mode, Postgres},
};
use serde::Serialize;
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    version,
    about,
    bin_name = "etl-performance",
    after_help = "No experiment is executed. Exit 0 for success, 1 for I/O errors, 2 for invalid input, 3 for missing or unverified required prerequisites."
)]
struct Cli {
    /// Emit one JSON document, including on input errors.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Resolve and validate a TOML experiment without executing it.
    Plan(Input),
    /// Inspect local prerequisites offline without starting services.
    Doctor(Input),
}

#[derive(clap::Args)]
struct Input {
    /// TOML file. Relative configuration paths use its directory.
    #[arg(value_name = "PLAN")]
    path: PathBuf,
    #[command(flatten)]
    overrides: Overrides,
}

fn human_plan(input: &Resolved) -> String {
    let plan = input.plan();
    let e = plan.experiment();
    let mode = match e.mode {
        Mode::Stock => "stock (uninstrumented upstream table_copy)",
        Mode::Diagnostic => "diagnostic (per-batch probes requested, unverified)",
    };
    let backend = match e.postgres {
        Postgres::Native { .. } => "native",
        Postgres::Docker { .. } => "docker",
    };
    let overrides = if input.overrides().is_empty() {
        "none".into()
    } else {
        input.overrides().join(", ")
    };
    let pairing = match &e.pairing {
        Some(p) => format!("{} pairs, seed {}", p.pairs, p.order_seed),
        None => "single revision".into(),
    };
    format!(
        "Supabase ETL initial COPY · {mode}
Plan SHA-256  {}
ETL revision  unresolved ({pairing})
Build         Linux, Rust {}, locked release, DuckLake feature
PostgreSQL    {} {backend}, fresh private cluster
Dataset       {:?}, {} rows, {:?}
Destinations  {:?}
Controls      1 table worker, 1 COPY child, pool 1, buffer off, {} warmups
Deadlines     setup {} s, child {} s, shutdown grace {} s
Overrides     {overrides}
No execution or build verification. Use --json for all resolved settings.",
        plan.digest().hex(),
        e.settings.toolchain(),
        e.settings.postgres_version(),
        e.dataset.scale,
        e.dataset.rows,
        e.dataset.widths,
        e.destinations,
        e.warmups,
        e.setup_timeout_s,
        e.child_timeout_s,
        e.shutdown_grace_s
    )
}

fn human_report(report: &Environment, passed: bool) -> String {
    let number = |n: Option<u64>| n.map_or_else(|| "unknown".into(), |n| n.to_string());
    let mut lines = vec![
        format!(
            "Local preflight · {:?} · {} {}",
            report.mode, report.os, report.architecture
        ),
        format!("Plan SHA-256  {}", report.plan_sha256.hex()),
        format!(
            "Available logical CPUs {} · host memory {} bytes · output disk {} bytes",
            number(report.available_logical_cpus.value().copied()),
            number(report.host_available_memory_bytes.value().map(|n| n.0)),
            number(report.output_available_disk_bytes.value().copied())
        ),
    ];
    for check in &report.checks {
        lines.push(format!(
            "{:?}  {}  {:?} — {}",
            check.requirement, check.name, check.status, check.detail
        ));
    }
    lines.push(
        if passed {
            "Required local checks passed. Deferred checks remain unverified."
        } else {
            "Required local checks failed or remain unknown."
        }
        .into(),
    );
    lines.join("\n")
}

fn write_output(
    json: bool,
    value: impl Serialize,
    human: impl FnOnce() -> String,
) -> io::Result<()> {
    let mut stream = io::stdout().lock();
    if json {
        serde_json::to_writer(&mut stream, &value)?;
        writeln!(stream)
    } else {
        writeln!(stream, "{}", human())
    }
}

fn execute(cli: Cli) -> Result<u8, Issue> {
    let (input, inspect) = match cli.command {
        Action::Plan(i) => (i, false),
        Action::Doctor(i) => (i, true),
    };
    let resolved = local::load(&input.path, input.overrides)?;
    let io_error = |_| Issue::new(ErrorKind::Io, "stdout", "Cannot write the report.");
    if inspect {
        let environment = doctor::inspect(&resolved)?;
        let passed = environment.required_checks_passed(resolved.plan());
        #[derive(Serialize)]
        struct Report<'a> {
            environment: &'a Environment,
            required_checks_passed: bool,
            overrides: &'a [&'static str],
        }
        write_output(
            cli.json,
            Report {
                environment: &environment,
                required_checks_passed: passed,
                overrides: resolved.overrides(),
            },
            || human_report(&environment, passed),
        )
        .map_err(io_error)?;
        Ok(if passed { 0 } else { 3 })
    } else {
        #[derive(Serialize)]
        struct Inspection<'a> {
            plan: &'a etl_performance::plan::Plan,
            overrides: &'a [&'static str],
        }
        write_output(
            cli.json,
            Inspection {
                plan: resolved.plan(),
                overrides: resolved.overrides(),
            },
            || human_plan(&resolved),
        )
        .map_err(io_error)?;
        Ok(0)
    }
}

fn argument_issue(error: &clap::Error) -> Issue {
    // Even the argument name can contain a pasted URL. Use only known labels.
    let invalid = error
        .get(ContextKind::InvalidArg)
        .map(|s| s.to_string())
        .unwrap_or_default();
    let field = [
        "--mode",
        "--width",
        "--rows",
        "--backend",
        "--destination",
        "--pg-bindir",
        "--json",
    ]
    .into_iter()
    .find(|f| invalid.split_whitespace().next() == Some(*f))
    .unwrap_or("arguments");
    let help = match error.kind() {
        ClapError::ArgumentConflict => "Remove duplicate or conflicting options. See --help.",
        ClapError::MissingRequiredArgument => "Specify the path to a TOML plan.",
        _ => match field {
            "--mode" => "Select stock or diagnostic.",
            "--width" => "Select 0, 8, 32 or 128.",
            "--rows" => "Use a positive integer in the supported dataset range.",
            "--destination" => "Select null or ducklake.",
            "--backend" => "Select native or docker.",
            _ => "Invalid command, option or value. See etl-performance --help.",
        },
    };
    Issue::new(ErrorKind::InvalidArguments, field, help)
}

fn main() -> ExitCode {
    let json = env::args_os().skip(1).any(|s| s == "--json");
    let result = match Cli::try_parse() {
        Ok(cli) => execute(cli),
        Err(e) if matches!(e.kind(), ClapError::DisplayHelp | ClapError::DisplayVersion) => {
            let text = e.to_string();
            if write_output(json, serde_json::json!({"text": &text}), || text).is_err() {
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => Err(argument_issue(&e)),
    };
    match result {
        Ok(code) => code.into(),
        Err(issue) => {
            if json {
                if write_output(true, serde_json::json!({"error": &issue}), String::new).is_err() {
                    return ExitCode::FAILURE;
                }
            } else {
                let _ = writeln!(io::stderr().lock(), "Error — {issue}");
            }
            if issue.kind == ErrorKind::Io {
                ExitCode::FAILURE
            } else {
                2.into()
            }
        }
    }
}
