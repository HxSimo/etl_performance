//! Canonical JSONB for the bounded generator domain. Parse decimal tokens
//! directly, never through a floating-point JSON value.
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid_jsonb";

pub(super) fn canonical(input: &str) -> Result<String> {
    let mut parser = Parser {
        input,
        remaining: 128,
    };
    let value = parser.value(0)?;
    if !parser.trim().is_empty() {
        return Err(INVALID);
    }
    Ok(value)
}

struct Parser<'s> {
    input: &'s str,
    remaining: u32,
}

impl Parser<'_> {
    fn trim(&mut self) -> &str {
        self.input = self.input.trim_start_matches([' ', '\n', '\r', '\t']);
        self.input
    }

    fn eat(&mut self, token: &str) -> bool {
        self.trim();
        if let Some(tail) = self.input.strip_prefix(token) {
            self.input = tail;
            true
        } else {
            false
        }
    }

    fn string(&mut self) -> Result<String> {
        let mut strings = serde_json::Deserializer::from_str(self.trim()).into_iter::<String>();
        let s = strings.next().and_then(|v| v.ok()).ok_or(INVALID)?;
        let n = strings.byte_offset();
        self.input = &self.input[n..];
        if s.contains('\0') {
            return Err(INVALID);
        }
        Ok(s)
    }

    fn value(&mut self, depth: u8) -> Result<String> {
        if depth > 20 {
            return Err(INVALID);
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(INVALID)?;
        if self.eat("{") {
            let mut fields = BTreeMap::new();
            if !self.eat("}") {
                loop {
                    let key = self.string()?;
                    if !self.eat(":") || fields.insert(key, self.value(depth + 1)?).is_some() {
                        return Err(INVALID);
                    }
                    if self.eat("}") {
                        break;
                    }
                    if !self.eat(",") {
                        return Err(INVALID);
                    }
                }
            }
            let entries = fields
                .into_iter()
                .map(|(k, v)| format!("{}:{v}", quote(&k)))
                .collect::<Vec<_>>();
            return Ok(format!("{{{}}}", entries.join(",")));
        }
        if self.eat("[") {
            let mut items = Vec::new();
            if !self.eat("]") {
                loop {
                    items.push(self.value(depth + 1)?);
                    if self.eat("]") {
                        break;
                    }
                    if !self.eat(",") {
                        return Err(INVALID);
                    }
                }
            }
            return Ok(format!("[{}]", items.join(",")));
        }
        for word in ["null", "true", "false"] {
            if self.eat(word) {
                return Ok(word.to_owned());
            }
        }
        if self.trim().starts_with('"') {
            return Ok(quote(&self.string()?));
        }
        let end = self
            .input
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(self.input.len());
        let (token, rest) = self.input.split_at(end);
        self.input = rest;
        number(token)
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("UTF-8 string")
}

fn number(token: &str) -> Result<String> {
    if token.len() > 128 {
        return Err(INVALID);
    }
    let body = token.strip_prefix('-').unwrap_or(token);
    let (mantissa, exponent) = match body.split_once(['e', 'E']) {
        Some((m, e)) => (
            m,
            e.parse::<i32>()
                .ok()
                .filter(|n| (-128..=128).contains(n))
                .ok_or(INVALID)?,
        ),
        None => (body, 0),
    };
    let (whole, frac) = match mantissa.split_once('.') {
        Some((_, "")) => return Err(INVALID),
        Some(pair) => pair,
        None => (mantissa, ""),
    };
    if whole.is_empty()
        || (whole.len() > 1 && whole.starts_with('0'))
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(INVALID);
    }
    let mut digits = format!("{whole}{frac}");
    let point = whole.len() as i32 + exponent;
    if point <= 0 {
        digits = format!("0.{}{digits}", "0".repeat((-point) as usize));
    } else if point as usize >= digits.len() {
        digits.push_str(&"0".repeat(point as usize - digits.len()));
    } else {
        digits.insert(point as usize, '.');
    }
    let mut s = digits.trim_start_matches('0');
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.');
    }
    if s.is_empty() {
        return Ok("0".into());
    }
    let sign = if token.starts_with('-') { "-" } else { "" };
    Ok(format!(
        "{sign}{}{s}",
        if s.starts_with('.') { "0" } else { "" }
    ))
}
