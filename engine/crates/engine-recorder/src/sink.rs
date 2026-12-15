//! In-memory gzip buffers, one per dataset, cut into S3 objects on each flush.
//!
//! Every row is one JSON line `{"t":<receive ms>,...}`. An object holds the
//! rows a dataset received between two flushes and is named
//! `<prefix><dataset>/dt=<YYYY-MM-DD>/<HHMMSS>_<first row ms>.jsonl.gz`
//! after its first row, so a day's objects list in time order.

use std::collections::BTreeMap;
use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;

pub type Ms = i64;

pub const MINUTE_MS: Ms = 60_000;
const DAY_MS: Ms = 86_400_000;

/// One dataset's rows since the last flush.
struct Sink {
    enc: GzEncoder<Vec<u8>>,
    first_ms: Ms,
    rows: u64,
}

/// A finished object, ready to upload.
#[derive(Debug)]
pub struct Batch {
    pub dataset: &'static str,
    pub key: String,
    pub body: Vec<u8>,
    pub rows: u64,
}

/// Every dataset's open buffer and when it last received a row.
#[derive(Default)]
pub struct Sinks {
    open: BTreeMap<&'static str, Sink>,
    last_row: BTreeMap<&'static str, Ms>,
}

impl Sinks {
    /// Appends one line; `line` is a whole JSON object without a newline.
    pub fn push(&mut self, dataset: &'static str, now: Ms, line: &str) {
        let sink = self.open.entry(dataset).or_insert_with(|| Sink {
            enc: GzEncoder::new(Vec::new(), Compression::default()),
            first_ms: now,
            rows: 0,
        });
        // Writing into a Vec cannot fail.
        let _ = sink.enc.write_all(line.as_bytes());
        let _ = sink.enc.write_all(b"\n");
        sink.rows += 1;
        self.last_row.insert(dataset, now);
    }

    /// Closes every open buffer into an object under `prefix`.
    pub fn take(&mut self, prefix: &str) -> Vec<Batch> {
        std::mem::take(&mut self.open)
            .into_iter()
            .filter_map(|(dataset, sink)| {
                let body = sink.enc.finish().ok()?;
                Some(Batch {
                    dataset,
                    key: object_key(prefix, dataset, sink.first_ms),
                    body,
                    rows: sink.rows,
                })
            })
            .collect()
    }

    pub fn last_row(&self, dataset: &str) -> Option<Ms> {
        self.last_row.get(dataset).copied()
    }
}

/// `{"t":<now>,"d":<raw>}`; `raw` must already be JSON text.
pub fn row(now: Ms, raw: &str) -> String {
    format!("{{\"t\":{now},\"d\":{raw}}}")
}

pub fn object_key(prefix: &str, dataset: &str, first_ms: Ms) -> String {
    let day = first_ms.div_euclid(DAY_MS);
    let secs = first_ms.rem_euclid(DAY_MS) / 1000;
    format!(
        "{prefix}{dataset}/dt={}/{:02}{:02}{:02}_{first_ms}.jsonl.gz",
        ymd(day),
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Days since 1970-01-01 as `YYYY-MM-DD` (proleptic Gregorian).
fn ymd(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn keys_follow_the_first_row() {
        // 2026-12-15T07:41:05.123Z
        let ms = 1_797_320_465_123;
        assert_eq!(
            object_key("live/", "bybit/tickers", ms),
            "live/bybit/tickers/dt=2026-12-15/074105_1797320465123.jsonl.gz"
        );
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(11_016), "2000-02-29");
    }

    #[test]
    fn take_returns_gzip_jsonl_and_empties_the_buffers() {
        let mut s = Sinks::default();
        s.push("a", 1_000, &row(1_000, "[1]"));
        s.push("a", 2_000, &row(2_000, "{\"x\":2}"));
        s.push("b", 3_000, &row(3_000, "null"));
        let batches = s.take("p/");
        assert_eq!(batches.len(), 2);
        let a = &batches[0];
        assert_eq!((a.dataset, a.rows), ("a", 2));
        let mut text = String::new();
        flate2::read::GzDecoder::new(a.body.as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(
            text,
            "{\"t\":1000,\"d\":[1]}\n{\"t\":2000,\"d\":{\"x\":2}}\n"
        );
        assert!(s.take("p/").is_empty());
        assert_eq!(s.last_row("a"), Some(2_000));
    }
}
