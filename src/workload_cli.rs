use super::{ErrorKind, Issue, Resolved, local, write_output};
use etl_performance::{
    config::Overrides,
    plan::Workload,
    workloads::{Catalog, Family, Selection, Source, default_catalog},
};
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Discover standalone recipes, in stable relative path order.
    List {
        #[arg(long, default_value_os_t = default_catalog())]
        catalog: PathBuf,
    },
    /// Preview a recipe, matrix, suite, family, versioned list or legacy plan.
    Inspect(Inspect),
}

#[derive(clap::Args)]
pub struct Inspect {
    /// An independent local recipe, matrix or suite.
    #[arg(group = "source")]
    file: Option<PathBuf>,
    #[arg(long, group = "source")]
    family: Option<Family>,
    /// Repeat in the required order. Every version must be explicit.
    #[arg(long = "reference", value_name = "NAME@VERSION", group = "source")]
    references: Vec<String>,
    /// Select the scalar (0) or an INT4 array (8, 32, 128).
    #[arg(long, group = "source")]
    width: Option<u16>,
    /// Search this directory for recipes when using a family or references.
    #[arg(long, conflicts_with_all = ["file", "width"])]
    catalog: Option<PathBuf>,
    /// Apply a v1 scale and preview trial counts without checking resources.
    #[arg(long)]
    plan: Option<PathBuf>,
    /// Check membership by full ID and identify the selected variant.
    #[arg(long)]
    variant_id: Option<String>,
}

fn output_error(_: io::Error) -> Issue {
    Issue::new(
        ErrorKind::Io,
        "stdout",
        "Cannot write the workload preview.",
    )
}

fn invalid(json: bool, message: String) -> Result<u8, Issue> {
    if json {
        let error = serde_json::json!({"kind":"invalid_configuration","field":"workload","message":message});
        write_output(true, serde_json::json!({"error":error}), String::new)
            .map_err(output_error)?;
    } else {
        let _ = writeln!(io::stderr().lock(), "Error — workload — {message}");
    }
    Ok(2)
}

pub fn with_plan(file: PathBuf, resolved: &Resolved, json: bool) -> Result<u8, Issue> {
    let selection = match Selection::resolve(Source::File(&file), Some(resolved.plan())) {
        Ok(s) => s,
        Err(e) => return invalid(json, e),
    };
    if let Err(e) = selection.check_plan(resolved) {
        return invalid(json, e);
    }
    #[derive(serde::Serialize)]
    struct Report<'a> {
        plan: &'a etl_performance::plan::Plan,
        overrides: &'a [&'static str],
        workload: &'a Selection,
    }
    write_output(
        json,
        Report {
            plan: resolved.plan(),
            overrides: resolved.overrides(),
            workload: &selection,
        },
        || selection.human(),
    )
    .map_err(output_error)?;
    Ok(0)
}

pub fn execute(command: Command, json: bool) -> Result<u8, Issue> {
    let Inspect {
        file,
        family,
        references,
        width,
        catalog,
        plan,
        variant_id,
    } = match command {
        Command::Inspect(args) => args,
        Command::List { catalog } => {
            let catalog = match Catalog::discover(&catalog) {
                Ok(c) => c,
                Err(e) => return invalid(json, e),
            };
            write_output(json, &catalog, || {
                catalog
                    .entries()
                    .iter()
                    .map(|e| {
                        format!(
                            "{}@{} {:?} {} rows {}",
                            e.name,
                            e.version,
                            e.family,
                            e.rows,
                            e.file.path.display()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .map_err(output_error)?;
            return Ok(0);
        }
    };
    let resolved = plan
        .as_deref()
        .map(|path| {
            local::resolve_file(
                path,
                Overrides {
                    width,
                    ..Overrides::default()
                },
            )
        })
        .transpose()?;
    let resolve = || {
        let discovered;
        let source = if let Some(path) = file.as_deref() {
            Source::File(path)
        } else if let Some(width) = width {
            Source::Width(Workload::try_from(width)?)
        } else if family.is_some() || !references.is_empty() {
            discovered = Catalog::discover(&catalog.unwrap_or_else(default_catalog))?;
            if let Some(f) = family {
                Source::Family(&discovered, f)
            } else {
                Source::Named(&discovered, &references)
            }
        } else if catalog.is_some() {
            return Err("--catalog requires --family or --reference".into());
        } else {
            Source::PlanWidths
        };
        Selection::resolve(source, resolved.as_ref().map(Resolved::plan))
    };
    let selection = match resolve() {
        Ok(s) => s,
        Err(e) => return invalid(json, e),
    };
    if let Some(id) = variant_id {
        let variant = match selection.single(Some(&id)) {
            Ok(v) => v,
            Err(e) => return invalid(json, e),
        };
        #[derive(serde::Serialize)]
        struct Chosen<'a> {
            selected_variant_id: &'a str,
            selection: &'a Selection,
        }
        write_output(
            json,
            Chosen {
                selected_variant_id: variant.id(),
                selection: &selection,
            },
            || format!("Selected {}\n{}", variant.id(), selection.human()),
        )
        .map_err(output_error)?;
    } else {
        write_output(json, &selection, || selection.human()).map_err(output_error)?;
    }
    Ok(0)
}

pub fn fixture(
    selection: super::SelectionInput,
    json: bool,
    run: Option<std::time::Duration>,
) -> Result<u8, Issue> {
    let super::SelectionInput {
        input,
        workload,
        matrix,
        variant: id,
    } = selection;
    let resolved = &etl_performance::local::load_isolated(&input.path, input.overrides)?;
    use etl_performance::cluster::fixture::Preparation;
    if matrix.is_some() && id.is_none() {
        return invalid(
            json,
            "--matrix requires --variant with a full variant ID".into(),
        );
    }
    let file = workload.as_deref().or(matrix.as_deref());
    let source = file.map(Source::File).unwrap_or(Source::PlanWidths);
    let selection = match Selection::resolve(source, Some(resolved.plan())) {
        Ok(s) => s,
        Err(e) => return invalid(json, e),
    };
    if matrix.is_some()
        && (selection.suite().is_some() || selection.groups()[0].matrix_file.is_none())
    {
        return invalid(json, "--matrix requires a matrix document".into());
    }
    let program =
        match Preparation::compile(resolved, &selection).and_then(|p| p.program(id.as_deref())) {
            Ok(p) => p,
            Err(e) => return invalid(json, e),
        };
    if let Some(timeout) = run {
        let cancel = super::cancellation("run")?;
        // This CLI process owns one trial and exits after publication. Adopt
        // orphans so that the dedicated group can be reaped even without init.
        rustix::process::set_child_subreaper(Some(rustix::process::Pid::INIT)).map_err(|_| {
            Issue::new(
                ErrorKind::Io,
                "run",
                "Cannot supervise orphaned driver processes.",
            )
        })?;
        let trial = match program.run(&cancel, timeout) {
            Ok(trial) => trial,
            Err(e) => return invalid(json, e),
        };
        write_output(json, &trial, || trial.summary()).map_err(output_error)?;
        return Ok(trial.exit_code());
    }
    let cancel = super::cancellation("fixture")?;
    let report = match program.certify(&cancel) {
        Ok(report) => report,
        Err(e) => return invalid(json, e),
    };
    write_output(json, &report, || report.summary()).map_err(output_error)?;
    Ok(if report.passed() { 0 } else { 3 })
}
