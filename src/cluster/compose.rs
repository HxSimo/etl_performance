//! Compose creates a stopped project. Only the inspected immutable container
//! ID can be started. Teardown never calls "down" or selects a project by name.
use super::*;
use crate::{doctor::postgres::SOCKET, probe};
use serde_json::{Value, json};
use std::{net::Ipv4Addr, process::Command};

const MOUNT: &str = "/var/lib/postgresql";
const DATA: &str = "/var/lib/postgresql/18/docker";
const SOCKET_DIR: &str = "/var/run/postgresql";
const CPU: i64 = 2_000_000_000;
const MEMORY: i64 = 4 * 1024 * 1024 * 1024;
const SHM: i64 = 128 * 1024 * 1024;
const OWNER: &str = "io.etl-performance.owner";
const RUN: &str = "io.etl-performance.run";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Evidence {
    project: String,
    repository_digest: String,
    image_id: String,
    daemon: Digest256,
    volume: Option<Volume>,
    network: Option<String>,
    container: Option<String>,
    started: Option<Started>,
    loopback_port: Option<u16>,
    effective_limits: Option<Limits>,
    host_listener_inode: Option<u64>,
    image_bindir: Option<String>,
    launch_intent: bool,
    create_complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Limits {
    nano_cpus: i64,
    memory_bytes: i64,
    shm_bytes: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Volume {
    name: String,
    identity: Digest256,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Started {
    pid: u32,
    started_at_sha256: Digest256,
    endpoint_id: String,
    address: Ipv4Addr,
}

fn full_id(id: &Value) -> Result<String> {
    let s = id.as_str().ok_or(Fault::Identity)?;
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Fault::Identity);
    }
    Ok(s.into())
}

fn image(image: &Value, reference: &str) -> Result<String> {
    let id = image["Id"].as_str().ok_or(Fault::MissingImage)?;
    Digest256::try_from(
        id.strip_prefix("sha256:")
            .ok_or(Fault::Identity)?
            .to_owned(),
    )
    .map_err(|_| Fault::Identity)?;
    if !image["RepoDigests"].as_array().is_some_and(|ds| {
        ds.iter()
            .any(|d| d == reference || d == &format!("docker.io/library/{reference}"))
    }) {
        return Err(Fault::MissingImage);
    }
    let config = &image["Config"];
    let env = config["Env"].as_array().ok_or(Fault::Mount)?;
    if !env.iter().any(|s| s == "PG_MAJOR=18")
        || !env.iter().any(|s| {
            s.as_str()
                .is_some_and(|v| v == "PG_VERSION=18.7" || v.starts_with("PG_VERSION=18.7-"))
        })
    {
        return Err(Fault::WrongVersion);
    }
    if !env.iter().any(|s| s == &format!("PGDATA={DATA}"))
        || !config["Volumes"]
            .as_object()
            .is_some_and(|v| v.len() == 1 && v.contains_key(MOUNT))
    {
        return Err(Fault::Mount);
    }
    Ok(id.into())
}

fn project(state: &journal::State) -> String {
    format!("etlpg{}", state.run)
}
fn owner(state: &journal::State) -> String {
    Digest256::of(state.token.as_bytes()).hex().to_owned()
}

fn manifest(j: &Journal, image: &str) -> Value {
    let name = project(&j.state);
    let labels = json!({(OWNER):owner(&j.state),(RUN):j.state.run});
    let mut args = vec![
        "postgres".to_owned(),
        "-h".into(),
        "*".into(),
        "-k".into(),
        SOCKET_DIR.into(),
        "-p".into(),
        "5432".into(),
    ];
    args.extend(sql::options());
    json!({
        "services":{"pg":{
            "container_name":format!("{name}-pg"),"image":image,"pull_policy":"never",
            "labels":labels,"command":args,"restart":"no","stop_signal":"SIGINT",
            "environment":{"PGDATA":DATA,"POSTGRES_PASSWORD_FILE":"/run/lab.pass",
                "POSTGRES_INITDB_ARGS":"--locale=C --encoding=UTF8 --auth-host=scram-sha-256 --auth-local=trust",
                "POSTGRES_HOST_AUTH_METHOD":"scram-sha-256","TZ":"UTC","LC_ALL":"C"},
            "volumes":[{"type":"volume","source":"data","target":MOUNT,"volume":{"nocopy":true}},
                {"type":"bind","source":"./socket","target":"/run/lab.socket","read_only":true,"bind":{"create_host_path":false}},
                {"type":"bind","source":"./pass","target":"/run/lab.pass","read_only":true,"bind":{"create_host_path":false}},
                {"type":"bind","source":"./pgpass","target":"/run/lab.pgpass","read_only":true,"bind":{"create_host_path":false}}],
            "networks":["private"],"ports":[{"target":5432,"host_ip":"127.0.0.1","protocol":"tcp"}],
            "cpus":2.0,"mem_limit":MEMORY,"shm_size":SHM,"logging":{"driver":"none"}
        }},
        "volumes":{"data":{"name":format!("{name}-data"),"driver":"local","labels":labels}},
        "networks":{"private":{"name":format!("{name}-net"),"driver":"bridge","labels":labels}}
    })
}

fn names(resource: Resource) -> (&'static str, &'static str) {
    match resource {
        Resource::Container => ("container", "pg"),
        Resource::Network => ("network", "net"),
        Resource::Volume => ("volume", "data"),
        _ => unreachable!(),
    }
}

fn labels(j: &Journal, labels: &Value) -> Result<()> {
    if !labels.is_object() {
        return Err(Fault::Identity);
    }
    if labels[OWNER] != owner(&j.state)
        || labels[RUN] != j.state.run
        || labels["com.docker.compose.project"] != project(&j.state)
    {
        return Err(Fault::IdentityConflict);
    }
    Ok(())
}

fn remember<T: PartialEq + Clone>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.get_or_insert(value.clone()) != &value {
        return Err(Fault::IdentityConflict);
    }
    Ok(())
}

fn mounts(c: &Value, j: &Journal, volume: &str) -> Result<()> {
    let mounts = c["Mounts"].as_array().ok_or(Fault::Mount)?;
    // Older v1 journals have no relay mount. They can only be recovered.
    let mut files = vec!["pass", "pgpass"];
    if j.has_socket_dir() {
        files.push("socket");
    }
    if mounts.len() != files.len() + 1
        || !mounts.iter().any(|m| {
            m["Type"] == "volume"
                && m["Name"] == volume
                && m["Destination"] == MOUNT
                && m["RW"] == true
        })
    {
        return Err(Fault::Mount);
    }
    for file in files {
        if !mounts.iter().any(|m| {
            m["Type"] == "bind"
                && m["Source"].as_str().map(Path::new) == Some(&j.work.join(file))
                && m["Destination"] == format!("/run/lab.{file}")
                && m["RW"] == false
        }) {
            return Err(Fault::Mount);
        }
    }
    Ok(())
}

fn binding(c: &Value) -> Result<u16> {
    let ports = c["NetworkSettings"]["Ports"]
        .as_object()
        .ok_or(Fault::Port)?;
    let mapping = ports
        .get("5432/tcp")
        .and_then(Value::as_array)
        .ok_or(Fault::Port)?;
    if ports.len() != 1 || mapping.len() != 1 || mapping[0]["HostIp"] != "127.0.0.1" {
        return Err(Fault::Port);
    }
    mapping[0]["HostPort"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|p| *p > 0)
        .ok_or(Fault::Port)
}

fn container(j: &Journal, c: &Value, ev: &mut Evidence) -> Result<bool> {
    labels(j, &c["Config"]["Labels"])?;
    if c["Name"] != format!("/{}-pg", ev.project)
        || c["Image"] != ev.image_id
        || c["Config"]["Image"] != ev.repository_digest
        || c["Config"]["Labels"]["com.docker.compose.service"] != "pg"
        || !c["Config"]["Env"]
            .as_array()
            .is_some_and(|env| env.iter().any(|v| v == &format!("PGDATA={DATA}")))
        || c["HostConfig"]["NetworkMode"] != format!("{}-net", ev.project)
        || c["HostConfig"]["Memory"] != MEMORY
        || c["HostConfig"]["NanoCpus"] != CPU
        || c["HostConfig"]["ShmSize"] != SHM
        || c["HostConfig"]["LogConfig"]["Type"] != "none"
    {
        return Err(Fault::Identity);
    }
    let published = &c["HostConfig"]["PortBindings"];
    let host = &published["5432/tcp"];
    if published.as_object().is_none_or(|p| p.len() != 1)
        || host.as_array().is_none_or(|p| p.len() != 1)
        || host[0]["HostIp"] != "127.0.0.1"
    {
        return Err(Fault::Port);
    }
    mounts(c, j, &ev.volume.as_ref().ok_or(Fault::Mount)?.name)?;
    ev.effective_limits = Some(Limits {
        nano_cpus: CPU,
        memory_bytes: MEMORY,
        shm_bytes: SHM,
    });
    remember(&mut ev.container, full_id(&c["Id"])?)?;
    let running = c["State"]["Running"].as_bool().ok_or(Fault::Identity)?;
    if let Some(started) = &ev.started {
        let last = c["State"]["StartedAt"].as_str().ok_or(Fault::Identity)?;
        if c["RestartCount"] != 0 || Digest256::of(last.as_bytes()) != started.started_at_sha256 {
            return Err(Fault::IdentityConflict);
        }
    }
    if running {
        if !ev.launch_intent || c["RestartCount"] != 0 {
            return Err(Fault::IdentityConflict);
        }
        let networks = c["NetworkSettings"]["Networks"]
            .as_object()
            .ok_or(Fault::Identity)?;
        let net = networks
            .get(&format!("{}-net", ev.project))
            .ok_or(Fault::Identity)?;
        if networks.len() != 1 || Some(full_id(&net["NetworkID"])?) != ev.network {
            return Err(Fault::IdentityConflict);
        }
        let pid = c["State"]["Pid"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
            .ok_or(Fault::Identity)?;
        let started = c["State"]["StartedAt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Fault::Identity)?;
        remember(
            &mut ev.started,
            Started {
                pid,
                started_at_sha256: Digest256::of(started.as_bytes()),
                endpoint_id: full_id(&net["EndpointID"])?,
                address: net["IPAddress"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or(Fault::Identity)?,
            },
        )?;
        remember(&mut ev.loopback_port, binding(c)?)?;
    }
    Ok(running)
}

impl Lease<'_> {
    fn docker_command(&self, argv: &[&str]) -> Result<Command> {
        let path = probe::search("docker")
            .ok_or(Fault::MissingTool)?
            .canonicalize()?;
        let mut cmd = process::command(&path, &self.journal.work, &self.journal.state.token);
        cmd.env("DOCKER_CONFIG", "/nonexistent")
            .env("COMPOSE_DISABLE_ENV_FILE", "1")
            .args(["--host", SOCKET])
            .args(argv);
        Ok(cmd)
    }

    fn docker(&mut self, argv: &[&str]) -> Result<String> {
        self.helper(&mut self.docker_command(argv)?)
    }

    fn daemon(&mut self) -> Result<Digest256> {
        let info = self.docker(&["info", "--format", "{{.ID}} {{.DockerRootDir}}"])?;
        let (id, root) = info.trim().split_once(' ').ok_or(Fault::Docker)?;
        let path = Path::new(root);
        if id.is_empty() || !path.is_absolute() {
            return Err(Fault::Docker);
        }
        if !self.releasing {
            let available = free(path);
            self.report.docker_storage.observe(available)?;
            if self.journal.state.compose.is_none() {
                require_capacity(available, self.load_bytes)?;
            }
            self.docker_root = Some(path.to_owned());
        }
        Ok(Digest256::of(info.trim().as_bytes()))
    }

    fn ev(&self) -> Result<&Evidence> {
        self.journal.state.compose.as_ref().ok_or(Fault::Identity)
    }

    fn object(&mut self, kind: &str, id: &str) -> Result<Value> {
        let raw = self.docker(&[kind, "inspect", "--format", "{{json .}}", id])?;
        serde_json::from_str(&raw).map_err(|_| Fault::Docker)
    }

    fn exists(&mut self, r: Resource) -> Result<bool> {
        let (kind, suffix) = names(r);
        let name = format!("{}-{suffix}", project(&self.journal.state));
        let filter = format!("name={name}");
        let mut args = vec![kind, "ls", "--filter", &filter, "--format"];
        if r == Resource::Container {
            args.extend(["{{.Names}}", "--all"])
        } else {
            args.push("{{.Name}}")
        }
        Ok(self.docker(&args)?.lines().any(|s| s == name))
    }

    // Only reconcile the exact intended names. Require independent labels
    // and object identity on every observation, including partial creation.
    fn observe(&mut self, r: Resource) -> Result<Option<Value>> {
        if !self.exists(r)? {
            return Ok(None);
        }
        let mut ev = self.ev()?.clone();
        if ev.project != project(&self.journal.state) {
            return Err(Fault::Identity);
        }
        let (kind, suffix) = names(r);
        let name = format!("{}-{suffix}", ev.project);
        let obj = self.object(kind, &name)?;
        if r != Resource::Container {
            labels(&self.journal, &obj["Labels"])?;
            if obj["Name"] != name {
                return Err(Fault::Identity);
            }
        }
        match r {
            Resource::Network => {
                if obj["Driver"] != "bridge" || obj["Scope"] != "local" {
                    return Err(Fault::Identity);
                }
                remember(&mut ev.network, full_id(&obj["Id"])?)?;
            }
            Resource::Volume => {
                if obj["Driver"] != "local"
                    || !obj["Options"].is_null() && obj["Options"] != json!({})
                    || !obj["Mountpoint"].is_string()
                    || !obj["CreatedAt"].is_string()
                {
                    return Err(Fault::Mount);
                }
                let identity = Digest256::of(
                    json!([
                        obj["Name"],
                        obj["CreatedAt"],
                        obj["Driver"],
                        obj["Mountpoint"],
                        obj["Labels"]
                    ])
                    .to_string()
                    .as_bytes(),
                );
                remember(&mut ev.volume, Volume { name, identity })?;
            }
            Resource::Container => {
                if let Err(e) = container(&self.journal, &obj, &mut ev) {
                    // Keep the specific diagnostic for the first bad manifest.
                    // A missing inspect response is not a contrary observation.
                    if obj["Image"].as_str().is_some_and(|v| v != ev.image_id)
                        || obj["Config"]["Image"]
                            .as_str()
                            .is_some_and(|v| v != ev.repository_digest)
                        || (e == Fault::Mount && obj["Mounts"].is_array() && ev.volume.is_some())
                        || (e == Fault::Port && obj["HostConfig"]["PortBindings"].is_object())
                    {
                        self.conflict(Conflict::Ownership);
                    }
                    return Err(e);
                }
            }
            _ => unreachable!(),
        }
        self.journal.state.compose = Some(ev);
        self.journal.record(self.journal.state.phase)?;
        Ok(Some(obj))
    }

    fn project_objects(&mut self) -> Result<Value> {
        if self.daemon()? != self.ev()?.daemon {
            return Err(Fault::IdentityConflict);
        }
        if self.report.recovery && !self.exists(Resource::Container)? {
            self.prove_absent(Resource::Container)?;
            return Err(Fault::Startup);
        }
        let net = self.observe(Resource::Network)?.ok_or(Fault::Identity)?;
        self.observe(Resource::Volume)?.ok_or(Fault::Identity)?;
        let c = self.observe(Resource::Container)?.ok_or(Fault::Startup)?;
        let volume = &self.ev()?.volume.as_ref().ok_or(Fault::Mount)?.name;
        let filter = format!("volume={volume}");
        let attached = self.docker(&[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{.ID}}",
        ])?;
        if Some(attached.trim()) != self.ev()?.container.as_deref() {
            if !attached.trim().is_empty() {
                return Err(Fault::IdentityConflict);
            }
            return Err(Fault::Mount);
        }
        if c["State"]["Running"] == true {
            let peers = net["Containers"].as_object().ok_or(Fault::Identity)?;
            let id = self.ev()?.container.as_deref().ok_or(Fault::Identity)?;
            let started = self.ev()?.started.as_ref().ok_or(Fault::Identity)?;
            if peers.len() != 1
                || peers
                    .get(id)
                    .is_none_or(|peer| peer["EndpointID"] != started.endpoint_id)
            {
                return Err(Fault::IdentityConflict);
            }
        }
        Ok(c)
    }

    pub(super) fn start_compose(&mut self) -> Result<()> {
        let Postgres::Docker { image_sha256 } = &self.input.plan().experiment().postgres else {
            return Err(Fault::Identity);
        };
        let reference = format!("postgres@sha256:{}", image_sha256.hex());
        self.docker(&["compose", "version", "--short"])?;
        let daemon = self.daemon()?;
        let info = self.object("image", &reference).map_err(|e| {
            if e == Fault::Helper {
                Fault::MissingImage
            } else {
                e
            }
        })?;
        let image_id = image(&info, &reference)?;
        let name = project(&self.journal.state);
        for r in [Resource::Volume, Resource::Network, Resource::Container] {
            if self.exists(r)? {
                return Err(Fault::Identity);
            }
        }
        if !self
            .docker(&[
                "container",
                "ls",
                "-aq",
                "--filter",
                &format!("label=com.docker.compose.project={name}"),
            ])?
            .trim()
            .is_empty()
        {
            return Err(Fault::Identity);
        }
        self.step(Phase::Init)?;
        let secret = journal::random()?;
        self.journal.add("pass", format!("{secret}\n").as_bytes())?;
        self.journal
            .add("pgpass", format!("*:*:*:postgres:{secret}\n").as_bytes())?;
        self.journal.add("socket", b"")?;
        let file = manifest(&self.journal, &reference).to_string();
        self.journal.add("compose.json", file.as_bytes())?;
        self.journal.state.compose = Some(Evidence {
            project: name.clone(),
            repository_digest: reference,
            image_id,
            daemon,
            volume: None,
            network: None,
            container: None,
            started: None,
            loopback_port: None,
            effective_limits: None,
            host_listener_inode: None,
            image_bindir: None,
            launch_intent: false,
            create_complete: false,
        });
        self.step(Phase::Launch)?;
        self.docker(&[
            "compose",
            "--project-directory",
            ".",
            "--env-file",
            "/dev/null",
            "-f",
            "compose.json",
            "-p",
            &name,
            "create",
            "--no-build",
            "--no-recreate",
            "--pull",
            "never",
            "pg",
        ])?;
        let created = self.project_objects()?;
        if created["State"]["Status"] != "created" {
            return Err(Fault::Identity);
        }
        let e = self.journal.state.compose.as_mut().ok_or(Fault::Identity)?;
        e.create_complete = true;
        e.launch_intent = true;
        let id = e.container.clone().ok_or(Fault::Identity)?;
        self.step(Phase::Waiting)?;
        self.docker(&["container", "start", &id])?;
        loop {
            match self.gate() {
                Ok(_) => break,
                Err(Fault::Readiness) => self.pause()?,
                Err(e) => return Err(e),
            }
        }
        let port = self.ev()?.loopback_port.ok_or(Fault::Port)?;
        self.journal.state.port = port;
        Ok(())
    }

    pub(super) fn record_listener(&mut self) -> Result<()> {
        let port = self.journal.state.port;
        self.journal
            .state
            .compose
            .as_mut()
            .ok_or(Fault::Identity)?
            .host_listener_inode = host_listener(port)?;
        Ok(())
    }

    pub(super) fn compose_gate(&mut self) -> Result<sql::Identity> {
        self.guard()?;
        let object = self.project_objects()?;
        let port = self.journal.state.port;
        if port != 0 && self.ev()?.loopback_port != Some(port) {
            return Err(Fault::IdentityConflict);
        }
        if object["State"]["Running"] != true {
            return Err(Fault::Startup);
        }
        let id = self.ev()?.container.clone().ok_or(Fault::Identity)?;
        // The image entrypoint also starts a temporary server. It is never PID 1.
        let raw = self.docker(&["exec", "--user", "postgres", &id, "/bin/sh", "-ec", PROOF])?;
        if raw.trim() == "conflict" {
            return Err(Fault::IdentityConflict);
        }
        if raw.trim() == "waiting" {
            return Err(Fault::Readiness);
        }
        let mut fields = raw.lines();
        let sys = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(Fault::Identity)?;
        let started = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(Fault::Identity)?;
        let free = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|v| v.checked_mul(1024));
        if !self.releasing {
            self.report.docker_storage.observe(free)?;
            require_capacity(free, self.load_bytes)?;
        }
        let bindir = fields.next().ok_or(Fault::MissingTool)?;
        if !matches!(bindir, "/usr/lib/postgresql/18/bin" | "/usr/local/bin") {
            return Err(Fault::Untrusted);
        }
        remember(
            &mut self
                .journal
                .state
                .compose
                .as_mut()
                .ok_or(Fault::Identity)?
                .image_bindir,
            bindir.to_owned(),
        )?;
        if fields.next().is_some() {
            return Err(Fault::Identity);
        }
        Ok(sql::Identity {
            // PROOF requires the final postmaster and the PID file to agree.
            pid: 1,
            data: DATA.into(),
            socket: SOCKET_DIR.into(),
            port: 5432,
            listen: "*",
            started,
            system_identifier: sys,
        })
    }

    pub(super) fn compose_client(&self, tcp: bool) -> Result<Command> {
        let ev = self.ev()?;
        let id = ev.container.as_deref().ok_or(Fault::Identity)?;
        let psql = format!(
            "{}/psql",
            ev.image_bindir.as_deref().ok_or(Fault::Identity)?
        );
        let mut args = vec!["exec"];
        let host = if tcp {
            args.extend([
                "-i",
                "--env",
                "PGPASSFILE=/run/lab.pgpass",
                "--env",
                "PGREQUIREAUTH=scram-sha-256",
                "--env",
                "PGGSSENCMODE=disable",
            ]);
            "/run/lab.socket"
        } else {
            args.extend(["--user", "postgres"]);
            SOCKET_DIR
        };
        args.extend(["--env", "PGSSLMODE=disable", id, &psql]);
        let mut cmd = self.docker_command(&args)?;
        cmd.args(sql::psql(host, 5432));
        Ok(cmd)
    }

    fn remove_object(&mut self, r: Resource) -> Result<()> {
        let Some(mut obj) = self.observe(r)? else {
            // A rename must not look like deletion. Look for the full ID or
            // the owner label even if the intended name is now absent.
            return self.prove_absent(r);
        };
        let ev = self.ev()?.clone();
        let id = match r {
            Resource::Container => {
                let id = ev.container.ok_or(Fault::Identity)?;
                if obj["State"]["Running"] == true {
                    if self.pinned() {
                        self.gate()?;
                    }
                    let seconds = self
                        .deadline
                        .saturating_duration_since(Instant::now())
                        .as_secs()
                        / 2;
                    self.docker(&[
                        "container",
                        "stop",
                        "--signal",
                        "SIGINT",
                        "--timeout",
                        &seconds.to_string(),
                        &id,
                    ])?;
                    obj = self.observe(r)?.ok_or(Fault::Identity)?;
                }
                if obj["State"]["Running"] != false
                    || obj["State"]["Pid"] != 0
                    || !matches!(
                        obj["State"]["Status"].as_str(),
                        Some("exited" | "created" | "dead")
                    )
                {
                    return Err(Fault::Identity);
                }
                id
            }
            Resource::Network => {
                if !obj["Containers"].as_object().is_some_and(|m| m.is_empty()) {
                    return Err(Fault::Identity);
                }
                ev.network.ok_or(Fault::Identity)?
            }
            Resource::Volume => {
                let volume = ev.volume.ok_or(Fault::Mount)?;
                if !self
                    .docker(&[
                        "container",
                        "ls",
                        "-aq",
                        "--filter",
                        &format!("volume={}", volume.name),
                    ])?
                    .trim()
                    .is_empty()
                {
                    return Err(Fault::Mount);
                }
                self.observe(r)?.ok_or(Fault::Identity)?;
                volume.name
            }
            _ => unreachable!(),
        };
        self.docker(&[names(r).0, "rm", &id])?;
        self.prove_absent(r)
    }

    fn prove_absent(&mut self, r: Resource) -> Result<()> {
        let kind = names(r).0;
        let filter = format!("label={OWNER}={}", owner(&self.journal.state));
        let mut args = vec![kind, "ls", "-q", "--filter", &filter];
        if r == Resource::Container {
            args.push("--all")
        }
        if !self.docker(&args)?.trim().is_empty() || self.exists(r)? {
            return Err(Fault::Identity);
        }
        Ok(())
    }

    pub(super) fn stop_compose(&mut self) -> Result<()> {
        if self.journal.state.compose.is_none() {
            return self.processes_gone();
        }
        let Postgres::Docker { image_sha256 } = &self.input.plan().experiment().postgres else {
            return Err(Fault::Identity);
        };
        if self.ev()?.repository_digest != format!("postgres@sha256:{}", image_sha256.hex())
            || self.daemon()? != self.ev()?.daemon
        {
            return Err(Fault::IdentityConflict);
        }
        // Reconcile allocations even when Compose failed before returning IDs.
        for r in [Resource::Network, Resource::Volume] {
            if let Err(e) = self.observe(r) {
                self.report.failed(r, e);
                return Err(e);
            }
        }
        let mut failed = false;
        for r in [Resource::Container, Resource::Network, Resource::Volume] {
            self.journal.record(Phase::Releasing)?;
            match self.remove_object(r) {
                Ok(()) => self.report.released(r),
                Err(e) => {
                    self.report.failed(r, e);
                    if e == Fault::IdentityConflict || self.journal.state.conflict.is_some() {
                        return Err(e);
                    }
                    if r == Resource::Container {
                        self.report.failed(Resource::Network, Fault::Identity);
                        self.report.failed(Resource::Volume, Fault::Identity);
                        return Err(e);
                    }
                    failed = true
                }
            }
        }
        if failed {
            return Err(Fault::Docker);
        }
        if !self.ev()?.create_complete {
            // Check again after all removals, including the case where the
            // Compose client exited before the daemon returned its IDs.
            for r in [Resource::Container, Resource::Network, Resource::Volume] {
                self.prove_absent(r)?;
            }
        }
        if let (Some(port), Some(inode)) =
            (self.ev()?.loopback_port, self.ev()?.host_listener_inode)
            && host_listener(port)? == Some(inode)
        {
            return Err(Fault::Port);
        }
        self.processes_gone()
    }
}

// A daemon may use NAT without a host socket. If a proxy is visible, check
// that original kernel socket specifically. A reused port belongs to someone else.
fn host_listener(port: u16) -> Result<Option<u64>> {
    let address = format!("0100007F:{port:04X}");
    Ok(fs::read_to_string("/proc/net/tcp")?
        .lines()
        .find_map(|line| {
            let f = line.split_whitespace().collect::<Vec<_>>();
            (f.get(1) == Some(&address.as_str()) && f.get(3) == Some(&"0A"))
                .then(|| f.get(9)?.parse().ok())?
        }))
}

// Fixed image-side inspection only, with no interpolation of plan or host input.
// Require the socket and the IPv4 listener in the final postmaster's fd table.
const PROOF: &str = r#"
if [ "$(cat /proc/1/comm)" != postgres ] || ! grep -q '^ready' "$PGDATA/postmaster.pid" 2>/dev/null; then
    echo waiting
    exit 0
fi
cd "$PGDATA"
conflict() { echo conflict; exit 0; }
test "$(pwd -P)" = /var/lib/postgresql/18/docker || conflict
test "$(readlink /proc/1/cwd)" = "$PGDATA" || conflict
test "$(sed -n 1p postmaster.pid)" = 1 || conflict
test "$(sed -n 2p postmaster.pid)" = "$PGDATA" || conflict
test "$(sed -n 4p postmaster.pid)" = 5432 || conflict
test "$(sed -n 5p postmaster.pid)" = /var/run/postgresql || conflict
tcp=$(awk '$2=="00000000:1538" && $4=="0A" {print $10}' /proc/net/tcp)
sock=$(awk '$8=="/var/run/postgresql/.s.PGSQL.5432" && $4=="00010000" {print $7}' /proc/net/unix)
fds=$(for file in /proc/1/fd/*; do readlink "$file" || true; done)
echo "$fds" | grep -Fxq "socket:[$tcp]"
echo "$fds" | grep -Fxq "socket:[$sock]"
bin=$(dirname "$(readlink /proc/1/exe)")
case "$bin" in /usr/lib/postgresql/18/bin|/usr/local/bin) ;; *) exit 1 ;; esac
"$bin/psql" --version | grep -Eq '^psql \(PostgreSQL\) 18\.7( |$)'
LC_ALL=C "$bin/pg_controldata" "$PGDATA" | awk '/^Database system identifier:/ {print $NF}'
sed -n 3p postmaster.pid
df -Pk . | awk 'END {print $4}'
echo "$bin"
"#;
