use super::{MAX_AXES, MAX_PREVIEW, MAX_SUITE, MAX_VALUES, MAX_VARIANTS, Plan, Result, Selection};
use crate::{Digest256, plan::Scale};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct Projection {
    pub variants: usize,
    pub rows_by_source: BTreeMap<&'static str, BTreeMap<u32, usize>>,
    pub total_dataset_bytes_bound: u64,
    pub plan_sha256: Option<Digest256>,
    pub plan_rows: Option<u32>,
    pub scale: Option<Scale>,
    pub revisions: Option<u64>,
    pub destinations: Option<u64>,
    pub pairs_per_cell: Option<u64>,
    pub warmups_per_treatment: Option<u64>,
    pub pairs: Option<u64>,
    pub measured_trials: Option<u64>,
    pub warmups: Option<u64>,
    pub executions: Option<u64>,
    pub unavailable: Option<&'static str>,
    pub max_variants: usize,
    pub max_axes: usize,
    pub max_values: usize,
    pub max_suite: usize,
    pub max_preview_bytes: usize,
}

impl Projection {
    pub(super) fn new(variants: usize, plan: Option<&Plan>) -> Result<Self> {
        let mut summary = Self {
            variants,
            rows_by_source: BTreeMap::new(),
            total_dataset_bytes_bound: 0,
            plan_sha256: plan.map(|p| p.digest().clone()),
            plan_rows: None,
            scale: None,
            revisions: None,
            destinations: None,
            pairs_per_cell: None,
            warmups_per_treatment: None,
            pairs: None,
            measured_trials: None,
            warmups: None,
            executions: None,
            unavailable: Some("no plan: revisions, destinations, repetitions and warmups unknown"),
            max_variants: MAX_VARIANTS,
            max_axes: MAX_AXES,
            max_values: MAX_VALUES,
            max_suite: MAX_SUITE,
            max_preview_bytes: MAX_PREVIEW,
        };
        if let Some(plan) = plan {
            let e = plan.experiment();
            summary.plan_rows = Some(e.dataset.rows);
            summary.scale = Some(e.dataset.scale);
            let revisions = if e.pairing.is_some() { 2 } else { 1 };
            let destinations = e.destinations.len() as u64;
            let warmups = u64::from(e.warmups);
            summary.revisions = Some(revisions);
            summary.destinations = Some(destinations);
            summary.warmups_per_treatment = Some(warmups);
            let overflow = "trial projection overflow";
            let cells = (variants as u64)
                .checked_mul(destinations)
                .ok_or(overflow)?;
            let treatments = cells.checked_mul(revisions).ok_or(overflow)?;
            let warmups = treatments.checked_mul(warmups).ok_or(overflow)?;
            summary.warmups = Some(warmups);
            if let Some(pairing) = &e.pairing {
                let per_cell = u64::from(pairing.pairs.get());
                let pairs = cells.checked_mul(per_cell).ok_or(overflow)?;
                let trials = pairs.checked_mul(revisions).ok_or(overflow)?;
                summary.pairs_per_cell = Some(per_cell);
                summary.pairs = Some(pairs);
                summary.measured_trials = Some(trials);
                summary.executions = Some(trials.checked_add(warmups).ok_or(overflow)?);
                summary.unavailable = None;
            } else {
                summary.unavailable = Some("single revision: v1 has no unpaired repetition count")
            }
        }
        Ok(summary)
    }
}

impl Selection {
    pub fn human(&self) -> String {
        let s = &self.summary;
        let mut lines = vec![format!(
            "{} source variants (limit {})",
            s.variants, s.max_variants
        )];
        if let (Some(scale), Some(rows)) = (s.scale, s.plan_rows) {
            lines.push(format!("Plan scale {scale:?}, default rows={rows}"));
        }
        for group in self.groups() {
            let factors = group
                .axes
                .iter()
                .map(|a| format!("{} ({})", a.path, a.values.len()))
                .collect::<Vec<_>>();
            if !factors.is_empty() {
                lines.push(format!(
                    "{} = {} variants",
                    factors.join(" × "),
                    group.count
                ));
            }
        }
        if let Some(reason) = s.unavailable {
            lines.push(format!("Measured trials unavailable — {reason}"));
        } else {
            lines.push(format!("{} variants × {} destinations × {} pairs = {} pairs × 2 revisions = {} measured trials",
                s.variants,s.destinations.unwrap(),s.pairs_per_cell.unwrap(),s.pairs.unwrap(),s.measured_trials.unwrap()));
        }
        if let Some(w) = s.warmups {
            lines.push(format!(
                "{} variants × {} destinations × {} revisions × {} warmups = {w} warmups",
                s.variants,
                s.destinations.unwrap(),
                s.revisions.unwrap(),
                s.warmups_per_treatment.unwrap()
            ));
        }
        if let Some(total) = s.executions {
            lines.push(format!("{total} projected executions"))
        }
        for v in self.variants() {
            let seed = v.seed.map_or_else(|| "none".into(), |s| s.to_string());
            lines.push(format!(
                "#{} {} {}@{} {:?} rows={} ({}) seed={} axes={} overrides={} max_bytes={}{}",
                v.ordinal,
                v.id(),
                v.name(),
                v.version(),
                v.family(),
                v.rows,
                v.rows_source,
                seed,
                serde_json::to_string(&v.coordinates).unwrap(),
                serde_json::to_string(&self.groups[v.group - 1].overrides).unwrap(),
                v.bounds.dataset_bytes,
                if v.schema_changed {
                    " SCHEMA CHANGED"
                } else {
                    ""
                }
            ));
        }
        lines.push("Use --json for ordered columns, bounds, file provenance and normalized identities. No rows generated.".into());
        lines.join("\n")
    }
}
