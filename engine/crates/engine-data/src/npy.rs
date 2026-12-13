//! Minimal `.npy` reader and writer for the layouts the engine meets:
//! 2-D C-order arrays of `<f8`/`<f4`/`<i8`, and 1-D structured arrays whose
//! fields are those types (passivbot's v9 candle shards).

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scalar {
    F8,
    F4,
    I8,
}

impl Scalar {
    fn parse(s: &str) -> Result<Self> {
        match s {
            "<f8" | "float64" => Ok(Self::F8),
            "<f4" | "float32" => Ok(Self::F4),
            "<i8" | "int64" => Ok(Self::I8),
            other => bail!("unsupported dtype {other}"),
        }
    }

    fn size(self) -> usize {
        match self {
            Self::F8 | Self::I8 => 8,
            Self::F4 => 4,
        }
    }

    fn read(self, b: &[u8]) -> f64 {
        match self {
            Self::F8 => f64::from_le_bytes(b[..8].try_into().expect("8 bytes")),
            Self::F4 => f32::from_le_bytes(b[..4].try_into().expect("4 bytes")) as f64,
            Self::I8 => i64::from_le_bytes(b[..8].try_into().expect("8 bytes")) as f64,
        }
    }
}

/// A 2-D table of f64, row-major. Structured arrays become one column per field.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub cols: usize,
    pub data: Vec<f64>,
}

impl Table {
    pub fn rows(&self) -> impl Iterator<Item = &[f64]> {
        self.data.chunks_exact(self.cols.max(1))
    }

    pub fn len(&self) -> usize {
        self.data.len().checked_div(self.cols).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn read(path: &Path) -> Result<Table> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    parse(&bytes).with_context(|| format!("parse {}", path.display()))
}

pub fn parse(bytes: &[u8]) -> Result<Table> {
    if bytes.len() < 10 || &bytes[..6] != b"\x93NUMPY" {
        bail!("not an npy file");
    }
    let (hlen, start) = match bytes[6] {
        1 => (u16::from_le_bytes([bytes[8], bytes[9]]) as usize, 10),
        2 | 3 => {
            if bytes.len() < 12 {
                bail!("truncated header");
            }
            (
                u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize,
                12,
            )
        }
        v => bail!("npy version {v}"),
    };
    let header = std::str::from_utf8(
        bytes
            .get(start..start + hlen)
            .ok_or_else(|| anyhow!("truncated header"))?,
    )?;
    let body = &bytes[start + hlen..];
    if field(header, "fortran_order").is_some_and(|v| v.starts_with("True")) {
        bail!("fortran order");
    }
    let descr = field(header, "descr").ok_or_else(|| anyhow!("no descr"))?;
    let shape = parse_shape(field(header, "shape").ok_or_else(|| anyhow!("no shape"))?)?;
    let fields: Vec<Scalar> = if descr.starts_with('[') {
        structured(descr)?
    } else {
        let s = Scalar::parse(quoted(descr).ok_or_else(|| anyhow!("bad descr"))?)?;
        let cols = match shape.as_slice() {
            [_] => 1,
            [_, c] => *c,
            _ => bail!("shape {shape:?}"),
        };
        if cols == 0 || (shape[0] > 0 && cols > body.len()) {
            bail!("shape {shape:?} does not fit {} body bytes", body.len());
        }
        vec![s; cols]
    };
    let rows = shape.first().copied().unwrap_or(0);
    if descr.starts_with('[') && shape.len() != 1 {
        bail!("structured shape {shape:?}");
    }
    let row_bytes: usize = fields.iter().map(|f| f.size()).sum();
    let need = rows
        .checked_mul(row_bytes)
        .filter(|&n| n <= body.len())
        .ok_or_else(|| anyhow!("body has {} bytes, too few for shape {shape:?}", body.len()))?;
    let mut data = Vec::with_capacity(rows * fields.len());
    for r in body[..need].chunks_exact(row_bytes.max(1)) {
        let mut off = 0;
        for f in &fields {
            data.push(f.read(&r[off..]));
            off += f.size();
        }
    }
    Ok(Table {
        cols: fields.len(),
        data,
    })
}

/// Writes `rows` of `cols` f64 as a version-1 `<f8` array.
pub fn write(path: &Path, cols: usize, data: &[f64]) -> Result<()> {
    let rows = data.len().checked_div(cols).unwrap_or(0);
    let mut header =
        format!("{{'descr': '<f8', 'fortran_order': False, 'shape': ({rows}, {cols}), }}");
    let unpadded = 10 + header.len() + 1;
    header.push_str(&" ".repeat((64 - unpadded % 64) % 64));
    header.push('\n');
    let mut out = Vec::with_capacity(10 + header.len() + data.len() * 8);
    out.extend_from_slice(b"\x93NUMPY\x01\x00");
    out.extend_from_slice(&(header.len() as u16).to_le_bytes());
    out.extend_from_slice(header.as_bytes());
    for v in data {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let tmp = path.with_extension("npy.part");
    let mut f = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(&out)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

/// The text after `'key':` in a header dict, up to the end of the header.
fn field<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let i = header.find(&format!("'{key}'"))?;
    let rest = &header[i + key.len() + 2..];
    Some(rest.trim_start().strip_prefix(':')?.trim_start())
}

fn quoted(s: &str) -> Option<&str> {
    let q = s.chars().next()?;
    if q != '\'' && q != '"' {
        return None;
    }
    let end = s[1..].find(q)? + 1;
    Some(&s[1..end])
}

fn parse_shape(s: &str) -> Result<Vec<usize>> {
    let inner = s
        .strip_prefix('(')
        .and_then(|r| r.split(')').next())
        .ok_or_else(|| anyhow!("bad shape"))?;
    inner
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<usize>().map_err(|e| anyhow!("shape {p}: {e}")))
        .collect()
}

/// `[('ts', '<i8'), ('o', '<f4'), ...]` -> field types in order.
fn structured(descr: &str) -> Result<Vec<Scalar>> {
    let end = descr.find(']').ok_or_else(|| anyhow!("bad descr"))?;
    let mut out = Vec::new();
    for tuple in descr[1..end].split(')') {
        let t = tuple.trim_start_matches([',', ' ', '(']);
        if t.is_empty() {
            continue;
        }
        let mut parts = t.split(',').map(str::trim);
        let _name = parts.next();
        let ty = parts
            .next()
            .and_then(quoted)
            .ok_or_else(|| anyhow!("bad field {t}"))?;
        if parts.next().is_some_and(|p| !p.is_empty()) {
            bail!("sub-array field {t}");
        }
        out.push(Scalar::parse(ty)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn npy(header: &str, body: &[u8]) -> Vec<u8> {
        let mut h = header.to_string();
        let pad = (64 - (10 + h.len() + 1) % 64) % 64;
        h.push_str(&" ".repeat(pad));
        h.push('\n');
        let mut out = b"\x93NUMPY\x01\x00".to_vec();
        out.extend_from_slice(&(h.len() as u16).to_le_bytes());
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn write_then_read_round_trips() {
        let dir = std::env::temp_dir().join(format!("npy-rt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.npy");
        let data = [1.0, 2.5, -3.0, 4.0, 5.0, 6.0];
        write(&p, 3, &data).unwrap();
        let t = read(&p).unwrap();
        assert_eq!(t.cols, 3);
        assert_eq!(t.data, data);
        assert!(!dir.join("x.npy.part").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_structured_mixed_types() {
        let mut body = Vec::new();
        for (ts, c) in [(1_000i64, 1.5f32), (2_000, 2.5)] {
            body.extend_from_slice(&ts.to_le_bytes());
            body.extend_from_slice(&c.to_le_bytes());
        }
        let b = npy(
            "{'descr': [('ts', '<i8'), ('c', '<f4')], 'fortran_order': False, 'shape': (2,), }",
            &body,
        );
        let t = parse(&b).unwrap();
        assert_eq!(t.cols, 2);
        assert_eq!(t.data, vec![1000.0, 1.5, 2000.0, 2.5]);
    }

    #[test]
    fn rejects_short_body_and_unknown_dtype() {
        let b = npy(
            "{'descr': '<f8', 'fortran_order': False, 'shape': (2, 2), }",
            &[0; 16],
        );
        assert!(parse(&b).is_err());
        let b = npy(
            "{'descr': '<u2', 'fortran_order': False, 'shape': (1,), }",
            &[0; 2],
        );
        assert!(parse(&b).is_err());
        let b = npy(
            "{'descr': '<f8', 'fortran_order': False, 'shape': (0, 7), }",
            &[],
        );
        assert!(parse(&b).unwrap().is_empty());
    }
}
