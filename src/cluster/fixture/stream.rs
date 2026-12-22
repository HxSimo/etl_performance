//! Bounded framing across arbitrary psql reads, including a split trailer
//! followed immediately by the independent acknowledgement of the next SQL.
use super::{Fault, Preflight, Result, Variant, binary, compiler};
use crate::workloads::{
    Cell,
    logical::{Comparison, Difference, Proof},
};
use serde::Serialize;

const HEADER: &[u8] = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0";
const ACK: &[u8] = b"copy_complete\n";

pub(super) fn query(v: &Variant) -> String {
    let columns = v
        .columns()
        .iter()
        .map(|c| compiler::quote(&c.name))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "COPY (SELECT {columns} FROM public.fixture ORDER BY {} ASC) TO STDOUT (FORMAT binary);\nSELECT 'copy_complete';\n",
        compiler::quote(v.sort_key())
    )
}

#[derive(Serialize, Clone, Copy)]
pub(super) struct Limits {
    max_record_bytes: u64,
    max_copy_bytes: u64,
    max_relay_response_bytes: u64,
}

impl Limits {
    pub(super) fn new(v: &Variant) -> Preflight<Self> {
        let overflow = "binary COPY size overflow";
        let record = v
            .columns()
            .iter()
            .try_fold(2u64, |size, c| {
                size.checked_add(4)?.checked_add(binary::maximum(c))
            })
            .ok_or(overflow)?;
        let rows = u64::from(v.rows());
        let copy = record
            .checked_mul(rows)
            .and_then(|n| n.checked_add(HEADER.len() as u64 + 2))
            .ok_or(overflow)?;
        // One 5-byte CopyData envelope per row, plus the header and trailer.
        // Reserve 4 KiB for CopyOutResponse, completion, ReadyForQuery and ACK.
        let wire = rows
            .checked_add(2)
            .and_then(|n| n.checked_mul(5))
            .and_then(|n| n.checked_add(4096))
            .and_then(|n| n.checked_add(copy))
            .ok_or(overflow)?;
        Ok(Self {
            max_record_bytes: record,
            max_copy_bytes: copy,
            max_relay_response_bytes: wire,
        })
    }
}

#[derive(Serialize)]
pub(super) struct Validation {
    pub proof: Proof,
    pub copy_bytes: u64,
    pub trailer_and_ack: bool,
    pub limits: Limits,
}

#[derive(Clone, Copy)]
enum State {
    Header,
    Count,
    Length,
    Value(usize),
    Ack,
    Done,
}

pub(in crate::cluster) struct Reader<'a> {
    variant: &'a Variant,
    limits: Limits,
    received: u64,
    state: State,
    field: Vec<u8>,
    row: Vec<Cell>,
    comparison: Comparison<'a>,
    pub(super) difference: Option<Difference>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(v: &'a Variant, limits: Limits) -> Self {
        Self {
            variant: v,
            limits,
            received: 0,
            state: State::Header,
            field: Vec::new(),
            row: Vec::with_capacity(v.columns().len()),
            comparison: Comparison::new(v),
            difference: None,
        }
    }

    pub(in crate::cluster) fn relay_limit(&self) -> u64 {
        self.limits.max_relay_response_bytes
    }

    pub(in crate::cluster) fn feed(&mut self, mut input: &[u8]) -> Result<bool> {
        while !input.is_empty() || matches!(self.state, State::Value(0)) {
            let needed = match self.state {
                State::Header => HEADER.len(),
                State::Count => 2,
                State::Length => 4,
                State::Value(n) => n,
                State::Ack => ACK.len(),
                State::Done => return Err(Fault::Transport),
            };
            let n = (needed - self.field.len()).min(input.len());
            if !matches!(self.state, State::Ack) {
                self.received = self
                    .received
                    .checked_add(n as u64)
                    .filter(|x| *x <= self.limits.max_copy_bytes)
                    .ok_or(Fault::Transport)?;
            }
            self.field.extend_from_slice(&input[..n]);
            input = &input[n..];
            if self.field.len() == needed {
                self.advance()?;
                self.field.clear();
            }
        }
        Ok(matches!(self.state, State::Done))
    }

    fn failure(&mut self, category: &'static str) -> Fault {
        self.difference = Some(self.comparison.difference(self.row.len(), category));
        Fault::Fixture
    }

    fn advance(&mut self) -> Result<()> {
        let columns = self.variant.columns();
        self.state = match self.state {
            State::Header if self.field == HEADER => State::Count,
            State::Count => match i16::from_be_bytes(self.field[..].try_into().unwrap()) {
                -1 => State::Ack,
                n if n as usize == columns.len() => State::Length,
                _ => return Err(self.failure("column_count")),
            },
            State::Length => {
                let length = i32::from_be_bytes(self.field[..].try_into().unwrap());
                match length {
                    -1 => self.push(Cell::Null)?,
                    n if n >= 0 && n as u64 <= binary::maximum(&columns[self.row.len()]) => {
                        State::Value(n as usize)
                    }
                    _ => return Err(self.failure("field_length")),
                }
            }
            State::Value(_) => {
                let cell = binary::decode(&columns[self.row.len()], &self.field)
                    .map_err(|e| self.failure(e))?;
                self.push(cell)?
            }
            State::Ack if self.field == ACK => State::Done,
            _ => return Err(Fault::Transport),
        };
        Ok(())
    }

    fn push(&mut self, cell: Cell) -> Result<State> {
        self.row.push(cell);
        if self.row.len() != self.variant.columns().len() {
            return Ok(State::Length);
        }
        self.comparison.row(&self.row).map_err(|d| {
            self.difference = Some(d);
            Fault::Fixture
        })?;
        self.row.clear();
        Ok(State::Count)
    }

    pub(super) fn finish(self, diff: &mut Option<Difference>) -> Result<Validation> {
        if !matches!(self.state, State::Done) {
            return Err(Fault::Transport);
        }
        let proof = self.comparison.finish().map_err(|d| {
            *diff = Some(d);
            Fault::Fixture
        })?;
        Ok(Validation {
            proof,
            copy_bytes: self.received,
            trailer_and_ack: true,
            limits: self.limits,
        })
    }
}
