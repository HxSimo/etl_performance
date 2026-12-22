//! Offline source tests. No PostgreSQL, Docker, ETL checkout or external helpers.
use etl_performance::{
    config::{Overrides, Resolved},
    local,
    workloads::{Cell, Rule, Selection, Source, Variant, default_catalog},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::tempdir;
#[path = "workloads/cli.rs"]
mod cli;
#[path = "workloads/matrices.rs"]
mod matrices;
#[path = "workloads/oracle.rs"]
mod oracle;
#[path = "workloads/validation.rs"]
mod validation;

const BYTEA: &str = include_str!("../workloads/component/bytea.toml");
const ORDERS: &str = include_str!("../workloads/application/ecommerce_orders.toml");
const GRID: &str = "matrices/bytea-size-null.toml";
const SMALL: &str = "matrices/bytea-smoke.toml";
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
fn plan(name: &str) -> Resolved {
    local::resolve_file(
        &root().join(format!("plans/{name}.toml")),
        Overrides::default(),
    )
    .unwrap()
}
fn load(path: impl AsRef<Path>) -> Selection {
    Selection::resolve(Source::File(&root().join(path)), None).unwrap()
}
fn document(path: impl AsRef<Path>) -> Value {
    serde_json::to_value(load(path)).unwrap()
}
fn single(s: &Selection) -> &Variant {
    s.single(None).unwrap()
}
fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    path
}
fn matrix(dir: &Path, recipe: &str, name: &str, changes: &str) -> PathBuf {
    write(
        dir,
        name,
        &format!("format_version=1\n[workload]\nfile='{recipe}'\n{changes}\n"),
    )
}
fn invalid(path: &Path) -> String {
    let e = Selection::resolve(Source::File(path), None)
        .err()
        .expect("invalid selection accepted");
    assert!(!e.is_empty());
    e
}

#[path = "workloads/fixture.rs"]
mod fixture;
