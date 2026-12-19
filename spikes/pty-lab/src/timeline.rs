use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineKind {
    Output,
    Idle,
    Step,
    Exit,
    Error,
}

#[derive(Debug, Serialize)]
pub struct TimelineEvent {
    pub ts: String,
    pub kind: TimelineKind,
    #[serde(flatten)]
    pub details: Value,
}

/// Escritor thread-safe do log `timeline.jsonl`.
pub struct TimelineWriter {
    writer: Mutex<BufWriter<File>>,
}

impl TimelineWriter {
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        Ok(Self {
            writer: Mutex::new(BufWriter::new(file)),
        })
    }

    pub fn record(&self, kind: TimelineKind, details: Value) -> io::Result<()> {
        let event = TimelineEvent {
            ts: now_iso8601_local(),
            kind,
            details,
        };
        let line = serde_json::to_string(&event)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("timeline mutex poisoned"))?;
        writeln!(guard, "{line}")?;
        guard.flush()
    }
}

/// Retorna timestamp ISO 8601 local com milissegundos e fuso (ex.: `2026-11-20T01:08:30.123-03:00`).
#[must_use]
pub fn now_iso8601_local() -> String {
    let now = SystemTime::now();
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as libc::time_t;
    let millis = dur.subsec_millis();

    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&secs, &mut tm) };
    if res.is_null() {
        return format!("{secs}.{millis:03}Z");
    }

    let year = tm.tm_year + 1900;
    let month = tm.tm_mon + 1;
    let day = tm.tm_mday;
    let hour = tm.tm_hour;
    let min = tm.tm_min;
    let sec = tm.tm_sec;
    let gmtoff = tm.tm_gmtoff;
    let sign = if gmtoff >= 0 { '+' } else { '-' };
    let abs_off = gmtoff.unsigned_abs();
    let off_h = abs_off / 3600;
    let off_m = (abs_off % 3600) / 60;

    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}{sign}{off_h:02}:{off_m:02}"
    )
}

/// Timestamp compacto para nomes de diretório padrão (`YYYYMMDD-HHMMSS`).
#[must_use]
pub fn compact_timestamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&secs, &mut tm) };
    if res.is_null() {
        return format!("{secs}");
    }
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
