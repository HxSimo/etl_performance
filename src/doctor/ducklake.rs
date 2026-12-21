use super::{Checks, check, deferred, present, skip};
use crate::{
    config::Resolved, environment::Requirement::Required, local::read_text,
    outcome::Availability::*,
};
use std::env;

const EXTENSIONS: [&str; 3] = ["ducklake", "icu", "postgres_scanner"];

pub(super) fn inspect(checks: &mut Checks, input: &Resolved) {
    let Some(root) = &input.extensions else {
        checks.push(skip("duckdb_dependency"));
        checks.extend(EXTENSIONS.map(|name| skip(&format!("{name}_extension_file"))));
        checks.push(skip("ducklake_runtime"));
        return;
    };

    let dependency = read_text(&input.checkout.join("Cargo.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| {
            Some(
                table
                    .get("workspace")?
                    .get("dependencies")?
                    .get("duckdb")?
                    .get("version")?
                    .as_str()?
                    .to_owned(),
            )
        });
    checks.push(match dependency.as_deref() {
        Some("=1.20001.0") => check("duckdb_dependency",Required,Available,
            "Working tree declares the audited DuckDB dependency for engine 2.0.1."),
        Some(_) => check("duckdb_dependency",Required,Incompatible,
            "Working tree dependency differs from the audited DuckDB pin. Recheck extension requirements."),
        None => check("duckdb_dependency",Required,Unknown,"Cannot identify the DuckDB dependency in the working tree."),
    });

    let platform = match env::consts::ARCH {
        "x86_64" => Some("linux_amd64"),
        "aarch64" => Some("linux_arm64"),
        _ => None,
    };
    for extension in EXTENSIONS {
        let name = &format!("{extension}_extension_file");
        let Some(platform) = platform else {
            checks.push(check(
                name,
                Required,
                Incompatible,
                "Vendored ETL extensions require Linux x86_64 or aarch64.",
            ));
            continue;
        };
        let relative = format!("2.0.1/{platform}/{extension}.duckdb_extension");
        checks.push(if present(&root.join(&relative)) {
            check(
                name,
                Required,
                Available,
                "Nonempty readable extension file. Digest and loadability unverified.",
            )
        } else {
            check(
                name,
                Required,
                Unavailable,
                format!("Provide {relative} under extension_root before running offline."),
            )
        });
    }
    checks.push(deferred("ducklake_runtime","Verify engine and extension digests, loadability, fresh PostgreSQL catalog, local files and independent reader later."));
}
