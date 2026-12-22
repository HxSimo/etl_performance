mod workload_cli;

use clap::{
    Parser, Subcommand,
    error::{ContextKind, ErrorKind as ClapError},
};
use etl_performance::{
    build, cluster,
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
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Parser)]
#[command(
    version,
    about,
    bin_name = "etl-performance",
    after_help = "Only run executes a trial. Exit 0 for success, 1 for I/O errors, 2 for invalid input, 3 for failed checks or execution."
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
    Plan {
        #[command(flatten)]
        input: Input,
        /// Inspect a source file alongside this v1 plan, replacing its implicit widths.
        #[arg(long, conflicts_with = "width", value_name = "FILE")]
        workload: Option<PathBuf>,
    },
    /// List or preview local source recipes without starting any helper.
    #[command(subcommand)]
    Workload(workload_cli::Command),
    /// Inspect local prerequisites offline without starting services.
    Doctor(Input),
    /// Prepare, certify and release exactly one source without ETL.
    Fixture(SelectionInput),
    /// Run one certified stock table_copy qualification against Null.
    Run {
        #[command(flatten)]
        selection: SelectionInput,
        /// Separate build deadline in seconds.
        #[arg(long, default_value = "7200")]
        build_timeout_s: std::num::NonZeroU32,
    },
    /// Provision, verify and release one isolated cluster without ETL.
    Cluster {
        #[command(flatten)]
        input: Input,
        /// Reconcile an inactive run in the original ancestor scope.
        #[arg(long, value_name = "RUN_ID")]
        recover: Option<String>,
    },
    /// Build trusted committed ETL source offline. Executes Cargo build scripts and CLI help.
    Build {
        #[command(flatten)]
        input: Input,
        /// Total preparation deadline, independent of trial deadlines.
        #[arg(long, default_value = "7200")]
        build_timeout_s: std::num::NonZeroU32,
    },
}

#[derive(clap::Args)]
struct SelectionInput {
    #[command(flatten)]
    input: Input,
    /// Replace the plan widths with a source recipe or suite.
    #[arg(long, conflicts_with_all = ["matrix", "width"], value_name = "FILE")]
    workload: Option<PathBuf>,
    /// Select a matrix by file and full variant ID.
    #[arg(long, conflicts_with = "width", value_name = "FILE")]
    matrix: Option<PathBuf>,
    /// Full SHA-256 ID resolved for this plan and effective row count.
    #[arg(long, value_name = "ID")]
    variant: Option<String>,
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

fn human_build(report: &build::Report<'_>) -> String {
    let mut lines = Vec::new();
    for b in &report.builds {
        let status = if b.reused { "reused" } else { "built" };
        lines.push(format!(
            "{:?} {} · {:?} · Rust {} · locked release + ducklake · {status}",
            b.request.role, b.commit, b.mode, b.rust
        ));
        lines.push(format!("Executable SHA-256  {}", b.executable_sha256.hex()));
        lines.push(format!("Manifest SHA-256    {}", b.manifest_sha256.hex()));
        lines.push(b.manifest.clone());
        if let Some(log) = &b.build_log {
            lines.push(log.clone());
        }
    }
    lines.push("Compilation and CLI help verified. PostgreSQL, DuckLake loading, COPY, correctness and probe qualification remain unverified.".into());
    lines.join("\n")
}

fn prepare(input: Input, json: bool, timeout: Duration) -> Result<u8, Issue> {
    let resolved = local::load(&input.path, input.overrides)?;
    let cancel = cancellation("build")?;
    build_report(resolved, json, timeout, cancel)
}

fn cancellation(field: &'static str) -> Result<Arc<AtomicBool>, Issue> {
    let cancel = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&cancel)).map_err(|_| {
            Issue::new(ErrorKind::Io, field, "Cannot install cancellation handler.")
        })?;
    }
    Ok(cancel)
}

fn build_report(
    resolved: Resolved,
    json: bool,
    timeout: Duration,
    cancel: Arc<AtomicBool>,
) -> Result<u8, Issue> {
    let io_error = |_| Issue::new(ErrorKind::Io, "stdout", "Cannot write the build report.");
    match build::prepare(&resolved, &cancel, timeout) {
        Ok(report) => {
            #[derive(Serialize)]
            struct Output<'a> {
                build: &'a build::Report<'a>,
                overrides: &'a [&'static str],
            }
            let output = Output {
                build: &report,
                overrides: resolved.overrides(),
            };
            write_output(json, output, || human_build(&report)).map_err(io_error)?;
            Ok(0)
        }
        Err(error) => {
            if json {
                write_output(true, serde_json::json!({"error":&error}), String::new)
                    .map_err(io_error)?;
            } else {
                let role = error.role.map(|r| format!("{r:?} ")).unwrap_or_default();
                let _ = writeln!(
                    io::stderr().lock(),
                    "Build failed — {role}{:?} — {}",
                    error.kind,
                    error.message
                );
                if let Some(code) = error.exit_code {
                    let _ = writeln!(io::stderr().lock(), "Subprocess exit code {code}.");
                }
                if let Some(log) = &error.build_log {
                    let _ = writeln!(io::stderr().lock(), "Build log  {log}");
                }
                if error.cleanup_failed {
                    let _ = writeln!(io::stderr().lock(), "Owned resource cleanup also failed.");
                }
            }
            Ok(if error.kind == build::Kind::Io { 1 } else { 3 })
        }
    }
}

fn execute(cli: Cli) -> Result<u8, Issue> {
    let (input, inspect) = match cli.command {
        Action::Plan {
            input,
            workload: None,
        } => (input, false),
        Action::Plan {
            input,
            workload: Some(file),
        } => {
            let resolved = local::load(&input.path, input.overrides)?;
            return workload_cli::with_plan(file, &resolved, cli.json);
        }
        Action::Workload(command) => return workload_cli::execute(command, cli.json),
        Action::Fixture(selection) => return workload_cli::fixture(selection, cli.json, None),
        Action::Run {
            selection,
            build_timeout_s,
        } => {
            return workload_cli::fixture(
                selection,
                cli.json,
                Some(Duration::from_secs(build_timeout_s.get().into())),
            );
        }
        Action::Doctor(i) => (i, true),
        Action::Cluster { input, recover } => {
            let input = if recover.is_some() {
                local::load_recovery(&input.path, input.overrides)?
            } else {
                local::load_isolated(&input.path, input.overrides)?
            };
            let cancel = cancellation("cluster")?;
            let report = cluster::check(&input, &cancel, recover.as_deref());
            write_output(
                cli.json,
                serde_json::json!({"cluster":&report, "overrides":input.overrides()}),
                || report.summary(),
            )
            .map_err(|_| Issue::new(ErrorKind::Io, "stdout", "Cannot write the cluster report."))?;
            return Ok(report.exit_code());
        }
        Action::Build {
            input,
            build_timeout_s,
        } => {
            return prepare(
                input,
                cli.json,
                Duration::from_secs(u64::from(build_timeout_s.get())),
            );
        }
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
