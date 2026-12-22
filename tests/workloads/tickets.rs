pub const TICKETS: &str = r#"format_version = 1

[dataset]
name = "support_tickets"
version = 1
family = "application"
rows = 1000
seed = 73

[[dataset.columns]]
name = "ticket_no"
type = "BIGINT"
generator = "sequence"
start = 1
step = 1
primary_key = true

[[dataset.columns]]
name = "body"
type = "TEXT"
generator = "variable_text"
min_bytes = 0
max_bytes = 700
null_ratio = 0.10

[[dataset.columns]]
name = "attachment"
type = "BYTEA"
generator = "binary"
size_bytes = 64
null_ratio = 0.50
"#;

pub const MATRIX: &str = r#"format_version = 1
[workload]
file = "new.toml"
[matrix.columns.body]
null_ratio = [0.1, 0.6]
[matrix.columns.attachment]
size_bytes = [64, 128]
"#;
