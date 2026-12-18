use crate::{
    domain::{ExportMetadata, TaskEvent, TaskRecord, TaskSummary},
    error::{FileToolsError, Result},
    redaction::redact_json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const EXPORT_SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Json,
    Csv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportSection {
    Records,
    Events,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPage {
    pub metadata: ExportMetadata,
    pub task: TaskSummary,
    pub records: Vec<TaskRecord>,
    pub events: Vec<TaskEvent>,
    pub next_after: Option<i64>,
}

impl ExportPage {
    pub fn redacted(&self, secrets: &BTreeSet<String>) -> Result<Value> {
        redact_json(&serde_json::to_value(self)?, secrets).pipe(Ok)
    }

    pub fn encode(&self, format: ExportFormat, secrets: &BTreeSet<String>) -> Result<Vec<u8>> {
        match format {
            ExportFormat::Json => Ok(serde_json::to_vec_pretty(&self.redacted(secrets)?)?),
            ExportFormat::Csv => self.encode_csv(secrets),
        }
    }

    fn encode_csv(&self, secrets: &BTreeSet<String>) -> Result<Vec<u8>> {
        if !self.events.is_empty() {
            return Err(FileToolsError::Export(
                "CSV export is limited to table-shaped task records".into(),
            ));
        }
        let redacted = self.redacted(secrets)?;
        let records = redacted
            .get("records")
            .and_then(Value::as_array)
            .ok_or_else(|| FileToolsError::Export("records are not an array".into()))?;
        let mut rows = Vec::new();
        for record in records {
            let object = record
                .as_object()
                .ok_or_else(|| FileToolsError::Export("record is not an object".into()))?;
            let mut row = BTreeMap::new();
            flatten_json("", &Value::Object(object.clone()), &mut row)?;
            rows.push(row);
        }
        let headers: BTreeSet<_> = rows.iter().flat_map(|row| row.keys().cloned()).collect();
        let mut output = String::new();
        output.push_str(
            &headers
                .iter()
                .map(|value| csv_cell(value))
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push('\n');
        for row in rows {
            output.push_str(
                &headers
                    .iter()
                    .map(|header| csv_cell(row.get(header).map_or("", String::as_str)))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            output.push('\n');
        }
        Ok(output.into_bytes())
    }
}

fn flatten_json(prefix: &str, value: &Value, output: &mut BTreeMap<String, String>) -> Result<()> {
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                let key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_json(&key, value, output)?;
            }
        }
        Value::Array(_) => {
            output.insert(prefix.to_string(), serde_json::to_string(value)?);
        }
        Value::Null => {
            output.insert(prefix.to_string(), String::new());
        }
        Value::Bool(value) => {
            output.insert(prefix.to_string(), value.to_string());
        }
        Value::Number(value) => {
            output.insert(prefix.to_string(), value.to_string());
        }
        Value::String(value) => {
            output.insert(prefix.to_string(), value.clone());
        }
    }
    Ok(())
}

fn csv_cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

trait Pipe: Sized {
    fn pipe<T>(self, function: impl FnOnce(Self) -> T) -> T {
        function(self)
    }
}

impl<T> Pipe for T {}
