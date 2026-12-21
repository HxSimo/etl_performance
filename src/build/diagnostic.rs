use super::{Error, Kind, Result, Supervisor, process::command};
use crate::{
    Digest256,
    etl::boundaries,
    plan::Mode,
    revision::{Source, inventory},
};
use proc_macro2::{TokenStream, TokenTree};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) const PATCH: &[u8] = include_bytes!("diagnostic.patch");

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Treatment {
    pub mode: Mode,
    pub patch_sha256: Option<Digest256>,
    pub build_source_sha256: Digest256,
    adapter: Option<String>,
    probes: Vec<String>,
    changed_files: BTreeMap<String, Digest256>,
    sync_observer_timeout_s: Option<u32>,
}

fn unsupported(reason: impl Into<String>) -> Error {
    Error::new(Kind::UnsupportedDiagnostic, reason)
}

pub(super) fn prepare(
    mode: Mode,
    source: &Source,
    stock: &Path,
    run: &Supervisor<'_>,
) -> Result<(PathBuf, Treatment)> {
    require_stock(stock, source, run)?;
    let mut treatment = Treatment {
        mode,
        patch_sha256: None,
        build_source_sha256: source.materialized_sha256.clone(),
        adapter: None,
        probes: Vec::new(),
        changed_files: BTreeMap::new(),
        sync_observer_timeout_s: None,
    };
    if mode == Mode::Stock {
        return Ok((stock.to_owned(), treatment));
    }
    for (boundary, file, blob) in boundaries(mode) {
        if source.blobs.get(file).map(String::as_str) != Some(blob) {
            return Err(unsupported(format!(
                "Unrecognized {boundary} boundary in {file}. No diagnostic patch applied."
            )));
        }
        treatment.probes.push(boundary.into());
    }
    apply(stock, run, treatment, PATCH, PATCHED)
}

fn apply(
    stock: &Path,
    run: &Supervisor<'_>,
    mut treatment: Treatment,
    bytes: &[u8],
    patched: &[(&str, &str)],
) -> Result<(PathBuf, Treatment)> {
    let root = run.dir.join("diagnostic");
    run.text(
        command("cp", run.dir).args(["-a", "stock", "diagnostic"]),
        unsupported("Cannot copy the stock export for diagnostics.").at("cp"),
        4096,
    )?;
    let patch = run.dir.join("diagnostic.patch");
    fs::write(&patch, bytes)?;
    let mut expected = inventory(stock)?;
    if inventory(&root)? != expected {
        return Err(unsupported("Diagnostic copy differs from stock."));
    }
    for check in [true, false] {
        let mut cmd = command("git", &root);
        cmd.env("GIT_CEILING_DIRECTORIES", run.dir)
            .args(["apply", "--whitespace=error"]);
        if check {
            cmd.arg("--check");
        }
        run.text(
            cmd.arg(&patch),
            unsupported("Exact diagnostic patch does not apply to the exported source.").at("git"),
            4096,
        )?;
    }
    // A changed file outside this list, an addition, a deletion or a mode
    // change also fails the full inventory comparison.
    for &(name, sha) in patched {
        let value = expected.get_mut(name).ok_or_else(|| Error::missing(name))?;
        value.1 = Digest256::try_from(sha.to_owned()).map_err(|_| Error::manifest())?;
        treatment
            .changed_files
            .insert(name.to_owned(), value.1.clone());
    }
    if expected != inventory(&root)? {
        return Err(unsupported("Diagnostic patch postimage mismatch."));
    }
    treatment.patch_sha256 = Some(Digest256::of(bytes));
    treatment.adapter = Some("etl_lab tracing v2, single table, immediate writes".into());
    treatment.build_source_sha256 = super::hash(&expected)?;
    treatment.sync_observer_timeout_s = Some(30);
    Ok((root, treatment))
}

const PATCHED: &[(&str, &str)] = &[
    (
        "crates/etl/src/lib.rs",
        "bb2c24d95b031b970d5dcc652eaa0d82387e00d38ffa4408bccdeeff70d54223",
    ),
    (
        "crates/etl/src/destination/async_result.rs",
        "abca5411af0d039d268a5fbe2b48a5639b468f4b15ab113335c5420bc6091c09",
    ),
    (
        "crates/etl/src/postgres/stream/table_copy.rs",
        "3049d023822a050f8b4e008173b2098f750061e78852b9334c23fc639bce57ee",
    ),
    (
        "crates/etl/src/runtime/concurrency/stream.rs",
        "330770748df250d5de3b8d2d9bb40a721ab781f5b3f599e5c18c269fd97ff871",
    ),
    (
        "crates/etl/src/replication/table_sync/copy.rs",
        "b1671d79635e46df44dce11a97b64ffdebe443ebb285d9e5d002e7eb55dedbe8",
    ),
    (
        "crates/etl/src/replication/table_sync/mod.rs",
        "c895ccff556299ac150240e7f6f3d11f1f7426a762fe338b84ae74848a28f466",
    ),
    (
        "crates/etl-destinations/src/ducklake/core.rs",
        "b5cea937e64c9e28f72ee1ae82953227aebe76bd104f44ed4f645b337835a340",
    ),
    (
        "crates/etl-destinations/src/ducklake/batches.rs",
        "36f95a3c14df37038002f1021dbba85881cd9c463c2a13893289922b82c38a11",
    ),
    (
        "crates/etl-benchmarks/src/table_copy.rs",
        "b7c111fddc77089aed1ea38ee979fcf0b8fbebce7cdb9fb73115c42130c4e0d3",
    ),
];

// Reserve the adapter's identifiers even in inactive modules. Tokenize only
// candidate files so comments and documentation cannot masquerade as code.
// This recognizes our treatment, not arbitrary third-party instrumentation.
const PROBE_NAMES: &[&str] = &["LAB", "LabBatch", "LabPartition", "LabWrite"];

fn probe_tokens(tokens: TokenStream, driver: bool) -> bool {
    let mut stack = vec![tokens.into_iter()];
    while let Some(stream) = stack.last_mut() {
        match stream.next() {
            None => {
                stack.pop();
            }
            Some(TokenTree::Group(group)) => stack.push(group.stream().into_iter()),
            Some(TokenTree::Ident(ident)) => {
                let name = ident.to_string();
                let name = name.trim_start_matches("r#");
                if PROBE_NAMES.contains(&name)
                    || name.starts_with("lab_")
                    || driver && name == "notify_on_table_sync_complete"
                {
                    return true;
                }
            }
            Some(TokenTree::Literal(literal)) => {
                let value = literal.to_string();
                if value.trim_start_matches('r').trim_matches('#') == r#""etl_lab""# {
                    return true;
                }
            }
            Some(TokenTree::Punct(_)) => {}
        }
    }
    false
}

fn require_stock(root: &Path, source: &Source, run: &Supervisor<'_>) -> Result<()> {
    for name in source.blobs.keys().filter(|name| name.ends_with(".rs")) {
        run.check()?;
        let text = crate::local::read_text(&root.join(name))?;
        let driver = name == "crates/etl-benchmarks/src/table_copy.rs";
        let candidate = text.contains("lab_")
            || text.contains("etl_lab")
            || PROBE_NAMES.iter().any(|s| text.contains(s))
            || driver && text.contains("notify_on_table_sync_complete");
        if !candidate {
            continue;
        }
        if PATCHED
            .iter()
            .any(|&(file, sha)| name == file && Digest256::of(text.as_bytes()).hex() == sha)
        {
            return Err(Error::unsupported(
                "Input already contains a laboratory patch postimage.",
            ));
        }
        let tokens = text.parse().map_err(|_| {
            Error::unsupported("Cannot distinguish laboratory probes in Rust source.")
        })?;
        if probe_tokens(tokens, driver) {
            return Err(Error::unsupported(
                "Input contains possible laboratory instrumentation. Select unmodified source.",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        build::hash,
        revision::{digest_file, snapshot},
    };
    use std::{
        process::Command,
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    #[test]
    fn diagnostic_patch_preserves_stock_and_changes_compiled_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let run = Supervisor {
            dir: dir.path(),
            cancel: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let stock = run.dir.join("stock");
        fs::create_dir(&stock).unwrap();
        let original = "fn main() {\n    println!(\"stock\");\n}\n";
        let changed = original.replace("stock", "observed");
        fs::write(stock.join("main.rs"), original).unwrap();
        let id = snapshot(&stock).unwrap();
        let mut treatment = Treatment {
            mode: Mode::Stock,
            patch_sha256: None,
            build_source_sha256: id.clone(),
            adapter: None,
            probes: Vec::new(),
            changed_files: BTreeMap::new(),
            sync_observer_timeout_s: None,
        };
        let stock_key = hash(&treatment).unwrap();
        treatment.mode = Mode::Diagnostic;
        assert_ne!(hash(&treatment).unwrap(), stock_key);
        let patch=b"--- a/main.rs\n+++ b/main.rs\n@@ -1,3 +1,3 @@\n fn main() {\n-    println!(\"stock\");\n+    println!(\"observed\");\n }\n";
        let (diagnostic, config) = apply(
            &stock,
            &run,
            treatment,
            patch,
            &[("main.rs", Digest256::of(changed.as_bytes()).hex())],
        )
        .unwrap();
        assert_eq!(config.patch_sha256, Some(Digest256::of(patch)));
        let diagnostic_key = hash(&config).unwrap();
        let mut changed_patch = config;
        changed_patch.patch_sha256 = Some(Digest256::of(PATCH));
        assert_ne!(hash(&changed_patch).unwrap(), diagnostic_key);
        assert_eq!(snapshot(&stock).unwrap(), id);
        assert_ne!(snapshot(&diagnostic).unwrap(), id);
        let compile = |root: &Path, name: &str| {
            let bin = run.dir.join(name);
            let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
            let status = Command::new(rustc)
                .args(["--edition=2024", "-O"])
                .arg(root.join("main.rs"))
                .arg("-o")
                .arg(&bin)
                .status()
                .unwrap();
            assert!(status.success());
            digest_file(&bin).unwrap()
        };
        assert_ne!(
            compile(&stock, "baseline"),
            compile(&diagnostic, "instrumented")
        );
    }
}
