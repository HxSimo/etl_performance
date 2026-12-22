//! One qualification, never a campaign. The only route to a stock launch
//! is the FnOnce callback inside the original live certification.
use super::*;
use crate::{
    build::{self, stock::Stock},
    local,
    measurement::{Measurement, Missing, Rows},
    outcome::{self, Check, DataEvidence, NotApplicable, SinkValidation},
    plan::{Destination, Mode, Settings},
};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
};

#[derive(Serialize)]
#[serde(transparent)]
pub struct Trial(Value);

impl Trial {
    pub fn exit_code(&self) -> u8 {
        if self.0["passed"] == true {
            0
        } else if self.0["publication"] == "failed" || self.0["build_error"]["kind"] == "io" {
            1
        } else {
            3
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "Stock table_copy → Null · {} · {}\nTrial {} · publication {}\nNo performance verdict.",
            self.0["stage"], self.0["status"], self.0["trial_sha256"], self.0["publication"]
        )
    }
}

fn save(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(name))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn private_parent(input: &Resolved) -> Preflight<PathBuf> {
    let ancestor = local::check_paths(input).map_err(|_| "invalid output path")?;
    let parent = input.output().parent().ok_or("missing output parent")?;
    if input.output().components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some(".etl-pg" | ".etl-performance-builds")
        )
    }) {
        return Err("output overlaps a private Lab scope".into());
    }
    let mut base = ancestor.clone();
    for part in parent
        .strip_prefix(&ancestor)
        .map_err(|_| "invalid output parent")?
        .components()
    {
        base.push(part);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&base)
            .map_err(|_| "cannot create private output parent")?;
    }
    if local::check_paths(input).ok().as_deref() != Some(parent) {
        return Err("output changed during preparation".into());
    }
    Ok(base)
}

// Keep all source identity digests, but omit user-supplied path strings.
fn redact_paths(doc: &mut Value) {
    match doc {
        Value::Object(map) => {
            map.remove("path");
            for value in map.values_mut() {
                redact_paths(value)
            }
        }
        Value::Array(values) => values.iter_mut().for_each(redact_paths),
        _ => (),
    }
}

impl Program<'_> {
    pub fn run(&self, cancel: &AtomicBool, timeout: Duration) -> Preflight<Trial> {
        let plan = self.input.plan().experiment();
        if plan.mode != Mode::Stock
            || plan.destinations != [Destination::Null]
            || plan.pairing.is_some()
            || plan.settings != Settings::reference()
        {
            return Err("run requires one unpaired stock treatment with destination null".into());
        }
        plan.dataset.validate_scale(self.selected.rows())?;
        let origin = self.selected.origin();
        for file in [
            // Width aliases are compiled into the Lab. Only external files can change.
            origin.width.is_none().then_some(&origin.recipe_file),
            origin.matrix_file.as_ref(),
            self.description.suite,
        ]
        .into_iter()
        .flatten()
        {
            if file.path.components().any(|c| {
                matches!(
                    c.as_os_str().to_str(),
                    Some(".etl-pg" | ".etl-performance-builds")
                )
            }) || Digest256::of(
                local::read_text(&file.path)
                    .map_err(|_| "cannot verify workload file")?
                    .as_bytes(),
            ) != file.file_sha256
            {
                return Err("workload input changed or overlaps private Lab storage".into());
            }
        }
        let parent = private_parent(self.input)?;
        let id = journal::random().map_err(|_| "cannot allocate trial identity")?;
        let mut source = json!(self.description);
        redact_paths(&mut source);
        let mut trial = json!({
            "schema_version":V1,"kind":"stock_null_qualification","status":"started","stage":"build",
            "trial_sha256":id,"mode":"stock","destination":"null","benchmark_sample":false,
            "passed":false,"metrics_valid":false,"observation":outcome::Observation::NotStarted,"warmups_executed":0,
            "plan_sha256":self.input.plan().digest(),"expected_rows":self.selected.rows(),
            "source":source,"publication":"pending"
        });
        let staging = tempfile::Builder::new()
            .prefix(".trial-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&parent)
            .map_err(|_| "cannot create private trial directory")?;
        let dir = staging.path();
        let initial = save(dir, "started.json", trial.to_string().as_bytes())
            .and_then(|_| save(dir, "plan.json", &serde_json::to_vec(self.input.plan())?))
            .and_then(|_| sync(dir))
            .and_then(|_| sync(&parent));
        if initial.is_err() {
            return Ok(publication_error(staging.keep(), trial));
        }
        let mut driver = driver::Observation::default();
        match Stock::prepare(self.input, cancel, timeout) {
            Err(e) => {
                trial["build_error"] = json!({"kind":e.kind,"role":e.role,"exit_code":e.exit_code,"cleanup_failed":e.cleanup_failed});
                let execution = match e.kind {
                    build::Kind::Timeout => Execution::TimedOut,
                    build::Kind::Interrupted => Execution::Cancelled,
                    build::Kind::MissingDependency | build::Kind::MissingTool => {
                        Execution::MissingCapability
                    }
                    build::Kind::UnsupportedRevision => Execution::UnsupportedConfiguration,
                    _ => Execution::Failed,
                };
                trial["execution"] = json!(execution);
                trial["status"] = json!(if execution == Execution::TimedOut {
                    "censored"
                } else {
                    "failed"
                });
            }
            Ok(stock) => {
                trial["provenance"] = json!(stock);
                match self.attempt(
                    cancel,
                    driver::Launch::Stock(&stock),
                    &mut driver,
                    &mut trial,
                ) {
                    Ok(fixture) => finish(&mut trial, &fixture, &driver),
                    Err(_) => {
                        trial["execution"] = json!(Execution::InvalidConfiguration);
                        trial["stage"] = json!("source");
                        trial["status"] = json!("invalid");
                    }
                }
            }
        }
        Ok(publish(
            staging.keep(),
            self.input.output(),
            trial,
            driver.raw.as_deref(),
        ))
    }

    pub(super) fn attempt(
        &self,
        cancel: &AtomicBool,
        launch: driver::Launch<'_>,
        out: &mut driver::Observation,
        doc: &mut Value,
    ) -> Preflight<PreparedSource<'_>> {
        let start = Instant::now();
        self.certify_with(cancel, |live, validation| {
            if !validation.proof.matches(self.selected)
                || !validation.trailer_and_ack
                || live.db.name != "postgres"
                || live.table == 0
                || live.publication == 0
            {
                return Err(Fault::Identity);
            }
            doc["source_setup_ns"] = json!(start.elapsed().as_nanos() as u64);
            doc["handoff"] = json!({"validation":validation,"table_oid":live.table,
                "publication_oid":live.publication,"publication_name":"bench_pub"});
            live.session.run(&mut driver::Job {
                launch,
                table: live.table,
                n: self.selected.rows().into(),
                out,
            })
        })
    }
}

pub(super) fn finish(doc: &mut Value, fixture: &PreparedSource<'_>, driver: &driver::Observation) {
    let cluster = &fixture.cluster;
    let evidence = |expected: bool| match fixture.validation.as_ref() {
        Some(v) => Measurement::Observed {
            value: DataEvidence {
                rows: Rows(v.proof.rows().into()),
                ordered_sha256: Digest256(
                    if expected {
                        v.proof.expected_sha256()
                    } else {
                        v.proof.observed_sha256()
                    }
                    .to_owned(),
                ),
            },
        },
        None => Measurement::Unavailable {
            reason: Missing::LostObservation,
        },
    };
    let valid = outcome::Validation {
        schema_version: V1,
        expected: evidence(true),
        source: evidence(false),
        source_truth: if fixture.data_validated {
            Check::Passed
        } else {
            Check::Incomplete
        },
        dispatch_counts_and_input_agreement: match driver.report_error {
            Some(driver::Problem::Counts) => Check::Incorrect,
            _ if driver.metrics.is_some() && fixture.data_validated => Check::Passed,
            _ => Check::Incomplete,
        },
        completion: if driver.success() {
            Check::Passed
        } else {
            Check::Incomplete
        },
        sink: SinkValidation::Null {
            persistent_data: NotApplicable::NotApplicable,
        },
    };
    let slots = cluster
        .slots_at_release
        .is_some_and(|s| s.active == 0 && s.inactive == 0)
        && cluster.released.contains(&Resource::Slots);
    let passed = fixture.passed() && slots && driver.success() && valid.outcome() == Check::Passed;
    let stage = if driver.primary.is_some() || !driver.cleanup.is_empty() {
        json!("driver")
    } else if cluster.error.is_some() {
        json!(fixture.stage)
    } else if cluster.finalization_error.is_some() {
        json!("finalization")
    } else if !slots || !cluster.passed {
        json!("release")
    } else {
        json!("complete")
    };
    let status = if passed {
        "succeeded"
    } else if cluster.execution == Execution::TimedOut {
        "censored"
    } else if matches!(
        driver.primary,
        Some(driver::Problem::Counts | driver::Problem::Treatment | driver::Problem::Timing)
    ) {
        "invalid"
    } else if driver.report_error.is_some() && driver.process.exit_code == Some(0) {
        "corrupt_evidence"
    } else {
        "failed"
    };
    let mut source = json!(fixture);
    redact_paths(&mut source);
    doc["fixture"] = source;
    doc["stage"] = stage;
    doc["status"] = json!(status);
    doc["passed"] = json!(passed);
    doc["execution"] = json!(cluster.execution);
    doc["validation"] = json!(valid);
    doc["observation"] = json!(if driver.success() {
        outcome::Observation::Complete
    } else if driver.process.spawned {
        outcome::Observation::Incomplete
    } else {
        outcome::Observation::NotStarted
    });
    doc["driver"] = json!(driver);
    doc["finish_evidence"] = if driver.success() {
        json!("inferred_from_audited_success_path")
    } else {
        Value::Null
    };
    doc["metrics_valid"] = json!(passed);
    if driver.metrics.is_some() {
        let n = fixture.source.variant.rows() as f64;
        doc["driver"]["lifetime_cpu_micros_per_row"] =
            json!(driver.process.lifetime_cpu_ns.map(|v| v as f64 / 1000. / n));
    }
}

fn publication_error(dir: PathBuf, mut doc: Value) -> Trial {
    doc["passed"] = json!(false);
    if doc["status"] == "succeeded" || doc["status"] == "started" {
        doc["status"] = json!("failed");
        doc["stage"] = json!("publication");
    }
    doc["publication"] = json!("failed");
    doc["metrics_valid"] = json!(false);
    doc["recovery_relative_to_output_parent"] = json!(dir.file_name().and_then(|p| p.to_str()));
    // A stranded staging directory must not advertise a published success.
    let bytes = doc.to_string();
    if save(&dir, "publication-failed.json", bytes.as_bytes()).is_ok() {
        let _ = fs::rename(dir.join("publication-failed.json"), dir.join("result.json"));
    }
    let _ = sync(&dir);
    Trial(doc)
}

pub(super) fn publish(
    staging: PathBuf,
    output: &Path,
    mut doc: Value,
    raw: Option<&[u8]>,
) -> Trial {
    doc["publication"] = json!("published");
    let result = (|| -> io::Result<()> {
        if let Some(raw) = raw {
            save(&staging, "upstream.json", raw)?
        }
        save(&staging, "result.json", doc.to_string().as_bytes())?;
        sync(&staging)?;
        renameat_with(CWD, &staging, CWD, output, RenameFlags::NOREPLACE)?;
        Ok(())
    })();
    if result.is_err() {
        return publication_error(staging, doc);
    }
    if output.parent().is_none_or(|parent| sync(parent).is_err()) {
        return publication_error(output.to_owned(), doc);
    }
    Trial(doc)
}
