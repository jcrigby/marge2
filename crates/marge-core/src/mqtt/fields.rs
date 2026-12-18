//! Reading a discovery payload field by field.
//!
//! Every field read is recorded. Whatever is left unread at the end is a
//! field Marge does not act on, and the payload is refused naming it: the
//! code that reads a field is the only list of what is accepted.

use std::cell::RefCell;
use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::number::py_repr_float;

/// Text fields accept any scalar; it reads the way Python would print it.
pub(super) fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => n.as_f64().map(py_repr_float),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) struct Fields<'a> {
    map: &'a Map<String, Value>,
    read: RefCell<BTreeSet<&'a str>>,
}

impl<'a> Fields<'a> {
    pub(super) fn new(map: &'a Map<String, Value>) -> Self {
        Fields { map, read: RefCell::new(BTreeSet::new()) }
    }

    /// The field's value, marking it read.
    pub(super) fn get(&self, key: &str) -> Option<&'a Value> {
        let (k, v) = self.map.get_key_value(key)?;
        self.read.borrow_mut().insert(k.as_str());
        Some(v)
    }

    pub(super) fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Fields that are accepted and change nothing Marge does.
    pub(super) fn ignore(&self, keys: &[&str]) {
        for k in keys {
            self.get(k);
        }
    }

    pub(super) fn text(&self, key: &str) -> Result<Option<String>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => scalar_text(v).map(Some).ok_or_else(|| format!("{key} is not text")),
        }
    }

    pub(super) fn flag(&self, key: &str, default: bool) -> Result<bool, String> {
        match self.get(key) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("{key} is not true or false")),
        }
    }

    /// A whole number of at least `min`, or None when absent.
    pub(super) fn count(&self, key: &str, min: u64) -> Result<Option<i64>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => match v.as_u64() {
                Some(n) if n >= min => i64::try_from(n).map(Some).map_err(|_| format!("{key} beyond {} is not implemented", i64::MAX)),
                _ => Err(format!("{key} is not a whole number of at least {min}")),
            },
        }
    }

    /// Refuse the payload if any field was never read.
    pub(super) fn finish(&self, domain: &str) -> Result<(), String> {
        let read = self.read.borrow();
        match self.map.keys().find(|k| !read.contains(k.as_str())) {
            Some(k) => Err(format!("{k} is not implemented for a {domain}")),
            None => Ok(()),
        }
    }
}
