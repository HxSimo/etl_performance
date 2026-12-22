//! Untimed preparation and certification. A program is sealed to a validated selection and
//! plan. A report contains observations, never a reusable database handle.
mod binary;
mod catalog;
mod compiler;
mod run;
mod stream;
use crate::workloads::logical::Difference;
pub use run::Trial;
pub(super) use stream::Reader;
use stream::{Limits, Validation};

use super::*;
use crate::workloads::{FileInfo, Group, Selection, Variant};
use catalog::Catalog;

type Preflight<T> = std::result::Result<T, String>;

/// One pass over all candidates, retaining no rendered scripts.
pub struct Preparation<'a> {
    input: &'a Resolved,
    selection: &'a Selection,
    peak: u64,
    cumulative: u64,
}

impl<'a> Preparation<'a> {
    pub fn compile(input: &'a Resolved, selection: &'a Selection) -> Preflight<Self> {
        selection.check_plan(input)?;
        let mut peak = 0;
        let mut cumulative = 0_u64;
        for v in selection.variants() {
            let (_, bytes) = compile(v)?;
            peak = peak.max(bytes);
            cumulative = cumulative
                .checked_add(bytes)
                .ok_or("selection load estimate overflow")?;
        }
        Ok(Self {
            input,
            selection,
            peak,
            cumulative,
        })
    }

    pub fn program(&self, id: Option<&str>) -> Preflight<Program<'a>> {
        let variant = self.selection.single(id)?;
        let (load, load_bytes) = compile(variant)?;
        Ok(Program {
            input: self.input,
            selected: variant,
            description: Description {
                resolution_version: V1,
                selection: self.selection.selection_kind(),
                suite: self.selection.suite(),
                candidates: self.selection.variants().len(),
                scale: self.input.plan().experiment().dataset.scale,
                plan_rows: self.input.plan().experiment().dataset.rows,
                plan_overrides: self.input.overrides(),
                origin: variant.origin(),
                variant,
                load_sql_sha256: Digest256::of(load.as_bytes()),
                estimated_load_bytes: load_bytes,
                peak_load_bytes: self.peak,
                cumulative_load_bytes: self.cumulative,
            },
            load,
        })
    }
}

fn compile(v: &Variant) -> Preflight<(String, u64)> {
    let context = |reason: String| {
        format!(
            "{} variant {} {:?}: {reason}",
            v.origin().path().display(),
            v.id(),
            v.coordinates()
        )
    };
    // Planning allowance for tuple/index overhead and multiple copies during
    // load. The live disk guard stays active regardless of this estimate.
    let bytes = v
        .bounds()
        .row_bytes
        .checked_add(256)
        .and_then(|n| n.checked_mul(u64::from(v.rows())))
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| context("load estimate overflow".into()))?;
    Ok((compiler::render(v).map_err(context)?, bytes))
}

#[derive(Serialize)]
struct Description<'a> {
    resolution_version: V1,
    selection: &'a str,
    suite: Option<&'a FileInfo>,
    candidates: usize,
    scale: crate::plan::Scale,
    plan_rows: u32,
    plan_overrides: &'a [&'static str],
    origin: &'a Group,
    variant: &'a Variant,
    load_sql_sha256: Digest256,
    estimated_load_bytes: u64,
    peak_load_bytes: u64,
    cumulative_load_bytes: u64,
}

pub struct Program<'a> {
    selected: &'a Variant,
    input: &'a Resolved,
    description: Description<'a>,
    load: String,
}

#[derive(Serialize, Debug, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Acquisition,
    Load,
    Vacuum,
    Publication,
    Catalog,
    Read,
    Handoff,
    Commit,
    Close,
}

#[derive(Serialize)]
pub struct PreparedSource<'a> {
    source: &'a Description<'a>,
    pub cluster: Report,
    stage: Stage,
    catalog: Option<Catalog>,
    certification: &'static str,
    benchmark_sample: bool,
    materialized: bool,
    passed: bool,
    client_completed: bool,
    data_validated: bool,
    validation: Option<Validation>,
    difference: Option<Difference>,
}

impl Program<'_> {
    pub fn load_sql(&self) -> &str {
        &self.load
    }
    pub fn load_sql_sha256(&self) -> &Digest256 {
        &self.description.load_sql_sha256
    }

    /// Acquire exactly one fresh cluster. Even a checked catalog is provisional
    /// until psql exits successfully and the lease is released and finalized.
    /// Preflight errors return Err. For attempted acquisitions, inspect
    /// `cluster.passed` and retain the whole report even on failure.
    pub fn prepare(&self, cancel: &AtomicBool) -> Preflight<PreparedSource<'_>> {
        self.prepare_with(cancel, |_, _| Ok(()))
    }

    /// One ordered source read. The live handoff occurs before commit, client
    /// completion and release. Only the returned report can attest all three.
    pub fn certify(&self, cancel: &AtomicBool) -> Preflight<PreparedSource<'_>> {
        self.certify_with(cancel, |_, _| Ok(()))
    }

    fn certify_with(
        &self,
        cancel: &AtomicBool,
        handoff: impl FnOnce(&mut Live<'_>, &Validation) -> Result<()>,
    ) -> Preflight<PreparedSource<'_>> {
        let limits = Limits::new(self.selected)?;
        if !self.matches(self.selected, &Digest256::of(self.load.as_bytes()))
            || compiler::render(self.selected)? != self.load
        {
            return Err("selected variant and load program disagree".into());
        }
        let mut validation = None;
        let mut difference = None;
        let mut report = self.prepare_with(cancel, |live, stage| {
            // The locked identity recheck is still part of the catalog stage.
            live.recheck(self)?;
            *stage = Stage::Read;
            let v = self.selected;
            let mut reader = Reader::new(v, limits);
            let streamed = live.session.copy(Command(&stream::query(v)), &mut reader);
            difference = reader.difference.take();
            streamed?;
            let checked = reader.finish(&mut difference)?;
            if !checked.proof.matches(self.selected) {
                return Err(Fault::Fixture);
            }
            *stage = Stage::Handoff;
            handoff(live, &checked)?;
            validation = Some(checked);
            Ok(())
        })?;
        report.difference = difference;
        if report.client_completed {
            report.validation = validation;
            report.data_validated = report.validation.is_some();
            if report.data_validated {
                report.certification = "certified";
            }
        }
        report.passed = report.cluster.passed && report.data_validated;
        Ok(report)
    }

    fn matches(&self, loaded: &Variant, sql: &Digest256) -> bool {
        let v = self.selected;
        let description = &self.description;
        description.resolution_version == V1
            && v.verified_identity()
            && description.variant.verified_identity()
            && description.variant.id() == v.id()
            && description.origin.recipe_sha256() == v.origin().recipe_sha256()
            && loaded.id() == v.id()
            && loaded.verified_identity()
            && loaded.origin().recipe_sha256() == v.origin().recipe_sha256()
            && loaded.columns() == v.columns()
            && loaded.rows() == v.rows()
            && loaded.seed() == v.seed()
            && loaded.sort_key() == v.sort_key()
            && *sql == description.load_sql_sha256
    }

    fn prepare_with(
        &self,
        cancel: &AtomicBool,
        consume: impl FnOnce(&mut Live<'_>, &mut Stage) -> Result<()>,
    ) -> Preflight<PreparedSource<'_>> {
        let v = self.description.variant;
        let dataset = &self.input.plan().experiment().dataset;
        dataset.validate_scale(v.rows()).map_err(|why| {
            format!(
                "{} variant {} {:?}: rows={} incompatible with {:?}. {why}",
                v.origin().path().display(),
                v.id(),
                v.coordinates(),
                v.rows(),
                dataset.scale
            )
        })?;
        let mut stage = Stage::Acquisition;
        let mut materialized = false;
        let mut catalog = None;
        let cluster = with_cluster(
            self.input,
            cancel,
            None,
            self.description.estimated_load_bytes,
            |mut session| {
                let db = session.database.clone();
                let mut live = self.materialize(&mut session, &db, &mut stage)?;
                materialized = true;
                consume(&mut live, &mut stage)?;
                catalog = Some(live.finish(&mut stage)?);
                stage = Stage::Close;
                session.close()
            },
        );
        Ok(PreparedSource {
            source: &self.description,
            client_completed: stage == Stage::Close && cluster.error.is_none(),
            benchmark_sample: false,
            materialized,
            passed: cluster.passed,
            data_validated: false,
            validation: None,
            difference: None,
            cluster,
            stage,
            catalog,
            certification: "uncertified",
        })
    }

    fn materialize<'s>(
        &self,
        session: &'s mut dyn Control,
        db: &sql::Database,
        stage: &mut Stage,
    ) -> Result<Live<'s>> {
        // The F9 inspection on this very session just proved zero slots and
        // absence of fixture and bench_pub. Nothing is pipelined across stages.
        *stage = Stage::Load;
        let table = oid(
            session,
            &format!(
                "{}SELECT 'committed:' || 'public.fixture'::regclass::oid::text;\n",
                self.load
            ),
            "committed:",
        )?;
        *stage = Stage::Vacuum;
        confirm(
            session,
            "VACUUM (ANALYZE) public.fixture;\nSELECT 'analyzed';\n",
            b"analyzed",
        )?;
        *stage = Stage::Publication;
        let publication = oid(
            session,
            "CREATE PUBLICATION bench_pub FOR TABLE public.fixture;\nSELECT 'published:' || (SELECT oid::text FROM pg_publication WHERE pubname='bench_pub');\n",
            "published:",
        )?;
        *stage = Stage::Catalog;
        // Hold the checked OID through handoff. No port/OID reattachment API.
        let query = concat!(
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\nLOCK TABLE public.fixture IN ACCESS SHARE MODE;\n",
            include_str!("fixture/catalog.sql")
        );
        let record = session.exchange(Command(query))?;
        let catalog: Catalog = serde_json::from_slice(&record).map_err(|_| Fault::Catalog)?;
        catalog.check(db, self.description.variant, table, publication)?;
        Ok(Live {
            session,
            catalog,
            db: db.clone(),
            table,
            publication,
            loaded: self.description.variant.clone(),
            sql: Digest256::of(self.load.as_bytes()),
        })
    }
}

// Construction stays private to this module. The transport can only send a
// sealed control command, never accept a caller-provided string.
pub(super) struct Command<'a>(&'a str);
impl Command<'_> {
    pub(super) fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

trait Control {
    fn run(&mut self, job: &mut driver::Job<'_>) -> Result<()>;
    fn copy(&mut self, command: Command<'_>, reader: &mut Reader<'_>) -> Result<()>;
    fn exchange(&mut self, command: Command<'_>) -> Result<Vec<u8>>;
}

impl Control for route::Session<'_> {
    fn run(&mut self, job: &mut driver::Job<'_>) -> Result<()> {
        self.run(job)
    }
    fn copy(&mut self, command: Command<'_>, reader: &mut Reader<'_>) -> Result<()> {
        self.copy(command, reader)
    }
    fn exchange(&mut self, command: Command<'_>) -> Result<Vec<u8>> {
        self.exchange(command)
    }
}

fn oid(session: &mut dyn Control, sql: &str, prefix: &str) -> Result<u32> {
    let reply = session.exchange(Command(sql))?;
    std::str::from_utf8(&reply)
        .ok()
        .and_then(|s| s.strip_prefix(prefix))
        .and_then(|s| s.parse().ok())
        .filter(|oid| *oid != 0)
        .ok_or(Fault::Fixture)
}

fn confirm(session: &mut dyn Control, sql: &str, expected: &[u8]) -> Result<()> {
    if session.exchange(Command(sql))? != expected {
        return Err(Fault::Fixture);
    }
    Ok(())
}

struct Live<'s> {
    session: &'s mut dyn Control,
    catalog: Catalog,
    db: sql::Database,
    table: u32,
    publication: u32,
    loaded: Variant,
    sql: Digest256,
}

impl Live<'_> {
    fn recheck(&mut self, program: &Program<'_>) -> Result<()> {
        if !program.matches(&self.loaded, &self.sql) {
            return Err(Fault::Identity);
        }
        self.catalog
            .check(&self.db, program.selected, self.table, self.publication)?;
        let record = self
            .session
            .exchange(Command(include_str!("fixture/catalog.sql")))?;
        let current: Catalog = serde_json::from_slice(&record).map_err(|_| Fault::Catalog)?;
        current.check(&self.db, program.selected, self.table, self.publication)?;
        self.catalog = current;
        Ok(())
    }

    fn finish(self, stage: &mut Stage) -> Result<Catalog> {
        *stage = Stage::Commit;
        confirm(self.session, "COMMIT;\nSELECT 'finished';\n", b"finished")?;
        Ok(self.catalog)
    }
}

#[cfg(test)]
mod qualification;
#[cfg(test)]
mod tests;

impl PreparedSource<'_> {
    pub fn passed(&self) -> bool {
        self.passed
    }

    pub fn summary(&self) -> String {
        let v = self.source.variant;
        let detail = match (&self.validation, &self.difference) {
            (Some(x), _) => format!(
                "{} rows · encoding {} · SHA-256 {}",
                x.proof.rows(),
                x.proof.encoding_version(),
                x.proof.observed_sha256()
            ),
            (_, Some(d)) => format!("row {} · {:?} · {}", d.position, d.column, d.category),
            _ => format!("{:?}", self.stage),
        };
        format!(
            "{}@{} {} · {}\n{detail}\n{}",
            v.name(),
            v.version(),
            v.id(),
            self.certification,
            self.cluster.summary()
        )
    }
}
