//! TOML and CLI inputs are untrusted. Never derive Debug or Serialize for
//! raw inputs or local bindings. Parser diagnostics can contain whole lines.
use crate::{
    Digest256, V1,
    plan::{
        Dataset, Destination, Experiment, Mode, Pairing, Plan, Postgres, RevisionRef, Scale,
        Settings, Workload,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    num::NonZeroU32,
    path::{Component, Path, PathBuf},
};

pub(crate) const DEFAULT_BINDIR: &str = "/usr/lib/postgresql/18/bin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    InvalidConfiguration,
    UnsupportedConfiguration,
    InvalidArguments,
    Io,
}

#[derive(Debug, Serialize)]
pub struct Issue {
    pub kind: ErrorKind,
    pub field: &'static str,
    pub message: &'static str,
    pub line: Option<usize>,
}

impl Issue {
    pub fn new(kind: ErrorKind, field: &'static str, message: &'static str) -> Self {
        Self {
            kind,
            field,
            message,
            line: None,
        }
    }
    pub(crate) fn invalid(field: &'static str, message: &'static str) -> Self {
        Self::new(ErrorKind::InvalidConfiguration, field, message)
    }
    fn unsupported(field: &'static str, message: &'static str) -> Self {
        Self::new(ErrorKind::UnsupportedConfiguration, field, message)
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.field)?;
        if let Some(line) = self.line {
            write!(f, " on line {line}")?;
        }
        write!(f, " — {}", self.message)
    }
}
impl std::error::Error for Issue {}

#[derive(Default, Deserialize, Clone, Copy, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Native,
    Docker,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    schema_version: Option<u16>,
    platform: Option<String>,
    etl_path: Option<String>,
    revision: Option<String>,
    candidate: Option<String>,
    output_root: Option<String>,
    backend: Backend,
    postgres_version: Option<String>,
    pg_bindir: Option<String>,
    image_digest: Option<String>,
    extension_root: Option<String>,
    mode: Option<Mode>,
    rows: Option<u32>,
    exploratory: bool,
    widths: Option<Vec<u16>>,
    destinations: Option<Vec<Destination>>,
    child_timeout_s: Option<NonZeroU32>,
    setup_timeout_s: Option<NonZeroU32>,
    shutdown_grace_s: Option<NonZeroU32>,
    warmups: Option<u32>,
    pairs: Option<NonZeroU32>,
    order_seed: Option<u64>,
}

#[derive(Default, clap::Args)]
pub struct Overrides {
    /// Select stock or explicitly request separate diagnostic probes.
    #[arg(long, value_enum)]
    pub mode: Option<Mode>,
    /// Replace the shape set with a single width (0, 8, 32 or 128).
    #[arg(long)]
    pub width: Option<u16>,
    /// Replace the sink set with one destination.
    #[arg(long, value_enum)]
    pub destination: Option<Destination>,
    /// Set rows to 1000 (smoke) or 100000 (reference). With exploratory = true
    /// in TOML, any valid positive count stays exploratory.
    #[arg(long)]
    pub rows: Option<u32>,
    /// Select a PostgreSQL backend. Its required inputs must still be present.
    #[arg(long, value_enum)]
    pub backend: Option<Backend>,
    /// Explicitly select a trusted local PostgreSQL bin directory.
    #[arg(long)]
    pub pg_bindir: Option<String>,
}

pub struct Resolved {
    plan: Plan,
    overrides: Vec<&'static str>,
    pub(crate) checkout: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) bindir: Option<PathBuf>,
    pub(crate) extensions: Option<PathBuf>,
    revision: String,
    candidate: Option<String>,
}

impl Resolved {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn overrides(&self) -> &[&'static str] {
        &self.overrides
    }
    pub fn local_refs(&self) -> (&str, Option<&str>) {
        (&self.revision, self.candidate.as_deref())
    }
    pub fn checkout(&self) -> &Path {
        &self.checkout
    }
    pub fn output(&self) -> &Path {
        &self.output
    }
}

fn revision_ref(value: &str, field: &'static str) -> Result<RevisionRef, Issue> {
    if value.is_empty()
        || value.starts_with('-')
        || value.ends_with('.')
        || value.contains("..")
        || value
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
    {
        return Err(Issue::invalid(
            field,
            "Use a simple local Git ref or object name without URL, options or revision operators.",
        ));
    }
    Ok(RevisionRef {
        unresolved_ref_sha256: Digest256::of(value.as_bytes()),
    })
}

fn local(base: &Path, field: &'static str, input: &str) -> Result<PathBuf, Issue> {
    let bad = || {
        Issue::invalid(
            field,
            "Use a nonempty local directory path without URLs, control characters or unsafe traversal.",
        )
    };
    if !base.is_absolute()
        || input.trim().is_empty()
        || input.starts_with('~')
        || input
            .chars()
            .any(|c| c.is_control() || ":@?=#\\".contains(c))
    {
        return Err(bad());
    }
    let path = base.join(input);
    if field != "output_root" {
        let relative_base = Path::new(input).is_relative().then_some(base);
        crate::local::check_traversal(&path, field, relative_base)?;
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) if field == "output_root" && name == ".git" => {
                return Err(bad());
            }
            Component::ParentDir if field != "output_root" && result.pop() => {}
            Component::ParentDir => return Err(bad()),
            other => result.push(other),
        }
    }
    if result.parent().is_none() {
        return Err(bad());
    }
    Ok(result)
}

fn fingerprint(path: &Path) -> Digest256 {
    Digest256::of(path.as_os_str().as_encoded_bytes())
}

fn parse_issue(source: &str, err: toml::de::Error) -> Issue {
    let line = err.span().map(|s| {
        source.as_bytes()[..s.start.min(source.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1
    });
    let key = line
        .and_then(|n| source.lines().nth(n - 1))
        .and_then(|s| s.split_once('='))
        .map(|(key, _)| key.trim());
    let mut issue = match key {
        Some("mode") => Issue::unsupported("mode", "Choose stock or diagnostic."),
        Some("destinations") => {
            Issue::unsupported("destinations", "Use an array containing null or ducklake.")
        }
        Some("backend") => Issue::unsupported("backend", "Choose native or docker."),
        Some("widths") => Issue::invalid(
            "widths",
            "Use an integer array with widths 0, 8, 32 or 128.",
        ),
        Some("rows") => Issue::invalid(
            "rows",
            "Use a positive integer in the supported dataset range.",
        ),
        Some("child_timeout_s" | "setup_timeout_s" | "shutdown_grace_s" | "pairs") => {
            Issue::invalid("deadline or pair count", "Use a positive 32-bit integer.")
        }
        _ if err.message().contains("unknown field") => Issue::invalid(
            "TOML",
            "Unknown field. Remove it or check the v1 configuration keys.",
        ),
        _ => Issue::invalid(
            "TOML",
            "Check syntax, field types, integer ranges and duplicate keys.",
        ),
    };
    issue.line = line;
    issue
}

impl Config {
    pub fn parse(source: &str) -> Result<Self, Issue> {
        toml::from_str(source).map_err(|e| parse_issue(source, e))
    }

    /// Resolve against the absolute configuration directory. Parent traversal
    /// checks existing prefixes before computing path fingerprints.
    ///
    /// ```
    /// use etl_performance::config::{Config, Overrides};
    /// use std::path::Path;
    /// let input = include_str!("../plans/smoke.toml");
    /// let resolved = Config::parse(input)?.resolve(Path::new("/lab/plans"), Overrides::default())?;
    /// assert_eq!(resolved.plan().experiment().dataset.rows, 1_000);
    /// # Ok::<(), etl_performance::config::Issue>(())
    /// ```
    pub fn resolve(mut self, base: &Path, cli: Overrides) -> Result<Resolved, Issue> {
        let version = self
            .schema_version
            .ok_or(Issue::invalid("schema_version", "Set schema_version = 1."))?;
        V1::try_from(version).map_err(|s| Issue::unsupported("schema_version", s))?;
        if self.platform.as_deref().is_some_and(|p| p != "linux") {
            return Err(Issue::unsupported("platform", "Only linux is supported."));
        }
        let settings = Settings::reference();
        if self
            .postgres_version
            .as_deref()
            .is_some_and(|v| v != settings.postgres_version())
        {
            return Err(Issue::unsupported(
                "postgres_version",
                "Use the PostgreSQL 18.7 reference pin.",
            ));
        }
        let overrides = self.apply(cli);
        let dataset = self.dataset()?;
        let warmups = self
            .warmups
            .unwrap_or(u32::from(dataset.scale != Scale::Smoke));
        let pairing = self.pairing()?;
        let checkout = local(
            base,
            "etl_path",
            self.etl_path.as_deref().ok_or(Issue::invalid(
                "etl_path",
                "Specify the local Supabase ETL checkout.",
            ))?,
        )?;
        let output = local(
            base,
            "output_root",
            self.output_root.as_deref().ok_or(Issue::invalid(
                "output_root",
                "Specify a new private output directory.",
            ))?,
        )?;
        let (postgres, bindir) = self.postgres(base)?;
        let revision = self
            .revision
            .ok_or(Issue::invalid("revision", "Provide a local Git reference."))?;
        let mut destinations = self.destinations.unwrap_or_else(|| vec![Destination::Null]);
        destinations.sort_unstable();
        let extensions = match (
            destinations.contains(&Destination::Ducklake),
            self.extension_root,
        ) {
            (true, dir) => Some(local(
                base,
                "extension_root",
                dir.as_deref().unwrap_or("extensions"),
            )?),
            (false, None) => None,
            (false, Some(_)) => {
                return Err(Issue::invalid(
                    "extension_root",
                    "Remove the extension root for a Null-only plan.",
                ));
            }
        };
        for input in [Some(&checkout), bindir.as_ref(), extensions.as_ref()]
            .into_iter()
            .flatten()
        {
            if output.starts_with(input) || input.starts_with(&output) {
                return Err(Issue::invalid(
                    "output_root",
                    "Keep output disjoint from checkout, tools and extensions.",
                ));
            }
        }

        let plan = Plan::new(Experiment {
            checkout_path_sha256: fingerprint(&checkout),
            revision: revision_ref(&revision, "revision")?,
            postgres,
            dataset,
            destinations,
            extension_root_sha256: extensions.as_deref().map(fingerprint),
            output_root_sha256: fingerprint(&output),
            mode: self.mode.unwrap_or(Mode::Stock),
            settings,
            child_timeout_s: self
                .child_timeout_s
                .unwrap_or(NonZeroU32::new(600).expect("positive constant")),
            setup_timeout_s: self
                .setup_timeout_s
                .unwrap_or(NonZeroU32::new(120).expect("positive constant")),
            shutdown_grace_s: self
                .shutdown_grace_s
                .unwrap_or(NonZeroU32::new(60).expect("positive constant")),
            warmups,
            pairing,
        })
        .map_err(|s| Issue::invalid("experiment", s))?;
        Ok(Resolved {
            plan,
            overrides,
            checkout,
            output,
            bindir,
            extensions,
            revision,
            candidate: self.candidate,
        })
    }

    fn apply(&mut self, cli: Overrides) -> Vec<&'static str> {
        let mut overrides = Vec::new();
        if let Some(mode) = cli.mode {
            self.mode = Some(mode);
            overrides.push("mode");
        }
        if let Some(rows) = cli.rows {
            self.rows = Some(rows);
            overrides.push("rows");
        }
        if let Some(width) = cli.width {
            self.widths = Some(vec![width]);
            overrides.push("widths");
        }
        if let Some(sink) = cli.destination {
            self.destinations = Some(vec![sink]);
            overrides.push("destinations");
        }
        if let Some(backend) = cli.backend {
            self.backend = backend;
            overrides.push("backend");
        }
        if let Some(dir) = cli.pg_bindir {
            self.pg_bindir = Some(dir);
            overrides.push("pg_bindir");
        }

        overrides
    }

    fn pairing(&self) -> Result<Option<Pairing>, Issue> {
        Ok(match self.candidate.as_deref() {
            Some(name) => Some(Pairing {
                candidate: revision_ref(name, "candidate")?,
                pairs: self
                    .pairs
                    .unwrap_or(NonZeroU32::new(12).expect("positive constant")),
                order_seed: self.order_seed.unwrap_or(1329),
            }),
            None if self.pairs.is_some() || self.order_seed.is_some() => {
                return Err(Issue::invalid(
                    "candidate",
                    "Pair counts and order seeds require a candidate revision.",
                ));
            }
            None => None,
        })
    }

    fn dataset(&mut self) -> Result<Dataset, Issue> {
        let rows = self.rows.ok_or(Issue::invalid(
            "rows",
            "Set rows to 1000, 100000 or a positive exploratory count.",
        ))?;
        let scale = match (self.exploratory, rows) {
            (true, _) => Scale::Exploratory,
            (false, 1000) => Scale::Smoke,
            _ => Scale::Reference,
        };
        let mut widths = self
            .widths
            .take()
            .unwrap_or_else(|| vec![0])
            .into_iter()
            .map(|w| Workload::try_from(w).map_err(|s| Issue::unsupported("widths", s)))
            .collect::<Result<Vec<_>, _>>()?;
        widths.sort_unstable();
        let dataset = Dataset {
            scale,
            rows,
            widths,
        };
        dataset
            .validate()
            .map_err(|s| Issue::invalid("rows or widths", s))?;
        Ok(dataset)
    }

    fn postgres(&self, base: &Path) -> Result<(Postgres, Option<PathBuf>), Issue> {
        match self.backend {
            Backend::Native if self.image_digest.is_none() => {
                let dir = local(
                    base,
                    "pg_bindir",
                    self.pg_bindir.as_deref().unwrap_or(DEFAULT_BINDIR),
                )?;
                Ok((
                    Postgres::Native {
                        bindir_sha256: fingerprint(&dir),
                    },
                    Some(dir),
                ))
            }
            Backend::Docker if self.pg_bindir.is_none() => {
                let digest = self
                    .image_digest
                    .as_deref()
                    .and_then(|s| s.strip_prefix("sha256:"))
                    .and_then(|s| Digest256::try_from(s.to_owned()).ok())
                    .ok_or(Issue::invalid(
                        "image_digest",
                        "Pin the PostgreSQL Docker image using sha256: followed by 64 hex digits.",
                    ))?;
                Ok((
                    Postgres::Docker {
                        image_sha256: digest,
                    },
                    None,
                ))
            }
            _ => Err(Issue::invalid(
                "backend",
                "Use pg_bindir only with native and image_digest only with docker.",
            )),
        }
    }
}
