//! Deterministic first difference, in path order, with JSON Pointer field locations.
use crate::{
    Result, config, file_sha256, http, invalid, sqlite,
    world::{Entry, World},
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Difference {
    pub kind: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual: Option<Value>,
}

impl Difference {
    /// The complete semantic witness, independent of probe order or temporary paths.
    pub fn failure_id(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }

    pub(crate) fn new(kind: &'static str, path: &str) -> Self {
        Self {
            kind,
            path: path.to_owned(),
            table: None,
            key: None,
            column: None,
            pointer: None,
            expected: None,
            actual: None,
        }
    }
    pub(crate) fn values(mut self, a: Value, b: Value) -> Self {
        self.expected = Some(a);
        self.actual = Some(b);
        self
    }
}

#[derive(Debug, Serialize)]
pub struct Diff {
    pub equivalent: bool,
    pub failure_id: Option<String>,
    pub first_difference: Option<Difference>,
}

pub(crate) fn pointer(prefix: &str, field: &str) -> String {
    format!("{prefix}/{}", field.replace('~', "~0").replace('/', "~1"))
}

pub(crate) fn fields(
    path: &str,
    at: &str,
    a: &Value,
    b: &Value,
    preserve: bool,
) -> Option<Difference> {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                let p = pointer(at, key);
                if let Some(d) = compare_field(path, &p, a.get(key), b.get(key), preserve) {
                    return Some(d);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                if let Some(d) =
                    compare_field(path, &format!("{at}/{i}"), a.get(i), b.get(i), false)
                {
                    return Some(d);
                }
            }
        }
        _ if a != b => {
            let mut d = Difference::new("field_changed", path).values(a.clone(), b.clone());
            d.pointer = Some(at.to_owned());
            return Some(d);
        }
        _ => {}
    }
    None
}

fn compare_field(
    path: &str,
    p: &str,
    a: Option<&Value>,
    b: Option<&Value>,
    preserve: bool,
) -> Option<Difference> {
    match (a, b) {
        (Some(x), Some(y)) => fields(path, p, x, y, preserve),
        (None, _) if preserve => None,
        _ => {
            let mut d = Difference::new(
                if a.is_none() {
                    "extra_field"
                } else {
                    "missing_field"
                },
                path,
            );
            d.pointer = Some(p.to_owned());
            d.expected = a.cloned();
            d.actual = b.cloned();
            Some(d)
        }
    }
}

fn sidecar(name: &str, a: &World, b: &World) -> bool {
    ["-wal", "-shm"].iter().any(|suffix| {
        name.strip_suffix(suffix).is_some_and(|base| {
            sqlite::is_db(base)
                && [a, b].iter().all(|w| {
                    !w.entries.contains_key(name)
                        || matches!(w.entries.get(base), Some(Entry::File(_)))
                })
        })
    })
}

fn compare_files(path: &str, left: &Path, right: &Path) -> Result<Option<Difference>> {
    if sqlite::is_db(path) {
        sqlite::compare(path, left, right)
    } else if http::is_transcript(path) {
        http::compare(path, left, right)
    } else if config::supported(path) {
        Ok(fields(
            path,
            "",
            &config::load(left)?,
            &config::load(right)?,
            false,
        ))
    } else {
        let (a, b) = (file_sha256(left)?, file_sha256(right)?);
        Ok((a != b).then(|| Difference::new("file_changed", path).values(json!(a), json!(b))))
    }
}

pub(crate) fn first(a: &World, b: &World) -> Result<Option<Difference>> {
    for path in a
        .entries
        .keys()
        .chain(b.entries.keys())
        .collect::<BTreeSet<_>>()
    {
        if sidecar(path, a, b) {
            continue;
        }
        let difference = match (a.entries.get(path), b.entries.get(path)) {
            (Some(Entry::Dir), Some(Entry::Dir)) => None,
            (Some(Entry::File(_)), Some(Entry::File(_))) => {
                compare_files(path, &a.file(path)?, &b.file(path)?)
                    .map_err(|e| invalid(format!("{path}: {e}")))?
            }
            (None, _) => Some(Difference::new("extra_file", path)),
            (_, None) => Some(Difference::new("missing_file", path)),
            _ => Some(Difference::new("file_type_changed", path)),
        };
        if difference.is_some() {
            return Ok(difference);
        }
    }
    Ok(None)
}

pub fn diff(a: &Path, b: &Path) -> Result<Diff> {
    let first_difference = first(&World::open(a)?, &World::open(b)?)?;
    Ok(Diff {
        equivalent: first_difference.is_none(),
        failure_id: first_difference
            .as_ref()
            .map(Difference::failure_id)
            .transpose()?,
        first_difference,
    })
}
