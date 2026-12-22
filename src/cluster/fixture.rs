//! Untimed preparation only. A program is sealed to a validated selection and
//! plan. A report contains observations, never a reusable database handle.
mod catalog;
mod compiler;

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
    Handoff,
    Close,
}

#[derive(Serialize)]
pub struct PreparedSource<'a> {
    source: &'a Description<'a>,
    pub cluster: Report,
    stage: Stage,
    catalog: Option<Catalog>,
    certification: &'static str,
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
        self.prepare_with(cancel, |live, _| live.finish())
    }

    fn prepare_with(
        &self,
        cancel: &AtomicBool,
        consume: impl FnOnce(Live<'_>, &Variant) -> Result<Catalog>,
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
        let mut catalog = None;
        let cluster = with_cluster(
            self.input,
            cancel,
            None,
            self.description.estimated_load_bytes,
            |mut session| {
                let db = session.database.clone();
                let live = self.materialize(&mut session, &db, &mut stage)?;
                catalog = Some(consume(live, v)?);
                stage = Stage::Close;
                session.close()
            },
        );
        Ok(PreparedSource {
            source: &self.description,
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
            "BEGIN READ ONLY;\nLOCK TABLE public.fixture IN ACCESS SHARE MODE;\n",
            include_str!("fixture/catalog.sql")
        );
        let record = session.exchange(Command(query))?;
        let catalog: Catalog = serde_json::from_slice(&record).map_err(|_| Fault::Catalog)?;
        catalog.check(db, self.description.variant, table, publication)?;
        *stage = Stage::Handoff;
        Ok(Live { session, catalog })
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
    fn exchange(&mut self, command: Command<'_>) -> Result<Vec<u8>>;
}

impl Control for route::Session<'_> {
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
}

impl Live<'_> {
    fn finish(self) -> Result<Catalog> {
        confirm(self.session, "COMMIT;\nSELECT 'finished';\n", b"finished")?;
        Ok(self.catalog)
    }
}

#[cfg(test)]
mod qualification;
#[cfg(test)]
mod tests;
