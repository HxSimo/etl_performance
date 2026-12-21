use super::{Checks, check, deferred, failed, skip, tool, version};
use crate::{
    Digest256,
    config::{DEFAULT_BINDIR, Resolved},
    environment::Requirement::Required,
    outcome::Availability::*,
    plan::Postgres,
    probe::{self, Failure},
};
use std::{env, path::Path};

const NATIVE: [&str; 5] = ["postgres", "initdb", "pg_ctl", "psql", "createdb"];
const DOCKER: [&str; 4] = [
    "docker",
    "docker_compose",
    "docker_daemon",
    "postgres_image",
];
const SOCKET: &str = "unix:///var/run/docker.sock";

fn native(checks: &mut Checks, input: &Resolved, dir: &Path) {
    // A file supplied for inspection must not grant execution rights to
    // arbitrary programs under an attacker-chosen PostgreSQL directory.
    let trusted = dir == Path::new(DEFAULT_BINDIR)
        || input.overrides().contains(&"pg_bindir")
        || env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d == dir));
    for name in NATIVE {
        let path = dir.join(name);
        if !trusted && probe::executable(&path) {
            checks.push(check(name,Required,Unknown,"Custom pg_bindir is outside PATH. Explicitly select a trusted directory with --pg-bindir."));
            continue;
        }
        let prefix = format!("{name} (PostgreSQL) ");
        checks.push(tool(
            name,
            Required,
            Some(path),
            &prefix,
            Some(input.plan().experiment().settings.postgres_version()),
        ));
    }
}

fn docker(checks: &mut Checks, digest: &Digest256) {
    let path = probe::search("docker");
    checks.push(tool(
        "docker",
        Required,
        path.clone(),
        "Docker version ",
        None,
    ));
    let Some(path) = path else {
        for name in &DOCKER[1..] {
            checks.push(check(
                name,
                Required,
                Unknown,
                "Docker CLI unavailable. Check the local Docker installation.",
            ));
        }
        return;
    };
    for (name, args) in [
        ("docker_compose", &["compose", "version", "--short"][..]),
        (
            "docker_daemon",
            &[
                "--host",
                SOCKET,
                "version",
                "--format",
                "{{.Server.Version}}",
            ][..],
        ),
    ] {
        let result = probe::run(&path, args);
        let capability = match result {
            Ok(out) => match version(out.trim_start_matches('v'), "") {
                Some(v) => check(name, Required, Available, format!("Reported version {v}.")),
                None => failed(name, Required, Failure::InvalidOutput),
            },
            Err(Failure::Failed) if name == "docker_daemon" => check(
                name,
                Required,
                Unavailable,
                "Cannot query the local daemon at /var/run/docker.sock. Check daemon access.",
            ),
            Err(e) => failed(name, Required, e),
        };
        let available = capability.status == Available;
        checks.push(capability);
        if name == "docker_daemon" && !available {
            checks.push(check(
                "postgres_image",
                Required,
                Unknown,
                "Local image cannot be inspected without daemon access.",
            ));
            return;
        }
    }

    let image = format!("postgres@sha256:{}", digest.hex());
    let result = probe::run(
        &path,
        &[
            "--host", SOCKET, "image", "inspect", "--format", "{{.Id}}", &image,
        ],
    );
    checks.push(match result {
        Ok(s)
            if s.trim()
                .strip_prefix("sha256:")
                .is_some_and(|hex| Digest256::try_from(hex.to_owned()).is_ok()) =>
        {
            check(
                "postgres_image",
                Required,
                Available,
                "Pinned postgres image present locally. Server version unverified.",
            )
        }
        Ok(_) => failed("postgres_image", Required, Failure::InvalidOutput),
        Err(Failure::Failed) => check(
            "postgres_image",
            Required,
            Unavailable,
            "Check that the pinned postgres image is already available locally.",
        ),
        Err(e) => failed("postgres_image", Required, e),
    });
}

pub(super) fn inspect(checks: &mut Checks, input: &Resolved) {
    match &input.plan().experiment().postgres {
        Postgres::Native { .. } => {
            if let Some(dir) = &input.bindir {
                native(checks, input, dir);
            }
            checks.extend(DOCKER.map(skip));
        }
        Postgres::Docker { image_sha256 } => {
            checks.extend(NATIVE.map(skip));
            docker(checks, image_sha256);
        }
    }
    checks.push(deferred("postgres_runtime","Confirm actual 18.7 server, logical WAL, durable settings and owned cluster identity in Task 4."));
}
