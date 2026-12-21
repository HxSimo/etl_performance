use super::*;
use std::collections::BTreeMap;

pub(super) const TUNING: &[(&str, &str)] = &[
    ("wal_level", "logical"),
    ("fsync", "on"),
    ("full_page_writes", "on"),
    ("synchronous_commit", "on"),
    ("jit", "off"),
    ("timezone", "UTC"),
    ("max_connections", "32"),
    ("max_wal_senders", "8"),
    ("max_replication_slots", "8"),
    ("shared_buffers", "128MB"),
    ("max_wal_size", "256MB"),
    ("min_wal_size", "80MB"),
    ("password_encryption", "scram-sha-256"),
];

pub(super) fn options() -> Vec<String> {
    TUNING
        .iter()
        .flat_map(|(name, value)| ["-c".into(), format!("{name}={value}")])
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    pub system_identifier: u64,
    pub started: u64,
}

impl Identity {
    pub fn stamp(&self) -> Stamp {
        Stamp {
            system_identifier: self.system_identifier,
            started: self.started,
        }
    }
}

pub(super) struct Identity {
    pub data: PathBuf,
    pub socket: PathBuf,
    pub port: u16,
    pub listen: &'static str,
    pub started: u64,
    pub system_identifier: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Server {
    system_identifier: String,
    start_epoch_s: u64,
    slots: u64,
    settings: BTreeMap<String, String>,
}

impl Server {
    pub fn stamp(&self) -> Option<Stamp> {
        Some(Stamp {
            system_identifier: self.system_identifier.parse().ok()?,
            started: self.start_epoch_s,
        })
    }

    pub fn matches(&self, id: &Identity) -> bool {
        self.system_identifier == id.system_identifier.to_string()
            && self.start_epoch_s == id.started
    }
}

pub(super) fn psql(host: &str, port: u16) -> Vec<String> {
    let keys = TUNING
        .iter()
        .map(|(key, _)| *key)
        .chain([
            "server_version",
            "server_version_num",
            "server_encoding",
            "data_directory",
            "unix_socket_directories",
            "listen_addresses",
            "port",
        ])
        .map(|key| format!("'{key}',current_setting('{key}')"))
        .collect::<Vec<_>>()
        .join(",");
    let query = format!(
        "BEGIN READ ONLY; SELECT json_build_object(
        'system_identifier',(pg_control_system()).system_identifier::text,
        'start_epoch_s',floor(extract(epoch from pg_postmaster_start_time()))::bigint,
        'slots',(select count(*) from pg_replication_slots),
        'settings',json_build_object({keys},'collate',datcollate,'ctype',datctype))
        FROM pg_database WHERE datname=current_database(); COMMIT;"
    );
    [
        "-X",
        "-w",
        "-qAt",
        "-v",
        "ON_ERROR_STOP=1",
        "-h",
        host,
        "-p",
        &port.to_string(),
        "-U",
        "postgres",
        "-d",
        "postgres",
        "-c",
        &query,
    ]
    .map(String::from)
    .to_vec()
}

pub(super) fn verify(mut server: Server, id: &Identity) -> Result<Server> {
    if !server.matches(id) {
        return Err(Fault::IdentityConflict);
    }
    let settings = &mut server.settings;
    let port = id.port.to_string();
    let expected = [
        ("data_directory", id.data.to_str().ok_or(Fault::Directory)?),
        (
            "unix_socket_directories",
            id.socket.to_str().ok_or(Fault::Directory)?,
        ),
        ("port", port.as_str()),
        ("listen_addresses", id.listen),
    ];
    if expected
        .iter()
        .any(|(key, value)| settings.get(*key).is_some_and(|s| s != value))
    {
        return Err(Fault::IdentityConflict);
    }
    if expected.iter().any(|(key, _)| !settings.contains_key(*key)) {
        return Err(Fault::Identity);
    }
    let version = settings
        .get("server_version")
        .and_then(|v| crate::doctor::version(v, ""));
    if version.as_deref() != Some("18.7")
        || settings.get("server_version_num").map(String::as_str) != Some("180007")
    {
        return Err(Fault::WrongVersion);
    }
    if server.slots != 0 {
        return Err(Fault::Slots);
    }
    for (name, value) in TUNING.iter().copied().chain([
        ("server_encoding", "UTF8"),
        ("collate", "C"),
        ("ctype", "C"),
    ]) {
        if settings.get(name).map(String::as_str) != Some(value) {
            return Err(Fault::Settings);
        }
    }
    if settings.len() != TUNING.len() + 9 {
        return Err(Fault::Settings);
    }
    // No installation strings, host path prefixes or extra server output.
    settings.insert("server_version".into(), "18.7".into());
    if id.listen == "127.0.0.1" {
        settings.insert("data_directory".into(), "work/data".into());
        settings.insert("unix_socket_directories".into(), "work/socket".into());
    }
    Ok(server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn read_only_gate_rejects_mismatches_and_unknown_output() {
        let id = Identity {
            data: "/owned".into(),
            socket: "/socket".into(),
            port: 12345,
            listen: "127.0.0.1",
            started: 12,
            system_identifier: 14,
        };
        let mut settings = json!({"server_version":"18.7 (test)","server_version_num":"180007","server_encoding":"UTF8","collate":"C","ctype":"C","port":"12345","data_directory":"/owned","unix_socket_directories":"/socket","listen_addresses":"127.0.0.1"});
        for (k, v) in TUNING {
            settings[k] = json!(v);
        }
        let correct =
            json!({"system_identifier":"14","start_epoch_s":12,"slots":0,"settings":settings});
        verify(serde_json::from_value(correct.clone()).unwrap(), &id).unwrap();
        for (k, v) in [
            ("port", "5432"),
            ("server_version_num", "190000"),
            ("server_version", "18.8"),
            ("data_directory", "/other"),
            ("jit", "on"),
            ("collate", "en_US"),
            ("fsync", "off"),
            ("max_wal_senders", "1"),
            ("unknown", "secret"),
        ] {
            let mut bad = correct.clone();
            bad["settings"][k] = json!(v);
            assert!(verify(serde_json::from_value(bad).unwrap(), &id).is_err());
        }
        for (k, v) in [
            ("system_identifier", json!("15")),
            ("slots", json!(1)),
            ("start_epoch_s", json!(10)),
        ] {
            let mut bad = correct.clone();
            bad[k] = v;
            assert!(verify(serde_json::from_value(bad).unwrap(), &id).is_err());
        }
    }
}
