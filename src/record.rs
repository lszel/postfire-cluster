//! Firebird 5 little-endian record images, indexed by RDB$FIELD_ID.
//! The caller supplies the format in effect when the journal entry was written.
//! Firebird sources: src/jrd/align.h, src/jrd/dfw.epp and src/common/TimeZoneUtil.cpp.
use crate::Result;
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Clone, Copy, Debug, Default)]
pub struct Field {
    pub kind: i32,
    pub sub: i32,
    pub scale: i32,
    pub len: usize,
    pub charset: i32,
}

type Blobs = BTreeMap<u64, Vec<u8>>;
type Values = Vec<Option<String>>;

impl Field {
    fn layout(&self) -> Result<(usize, usize)> {
        let (align, width) = match self.kind {
            0 if self.len == 0 => (1, 0), // hole left by a dropped field
            23 => (1, 1),
            7 => (2, 2),
            8 | 10 | 12 | 13 => (4, 4),
            28 | 261 => (4, 8),
            35 => (8, 8),
            29 => (4, 12),
            16 | 24 | 27 => (8, 8),
            25 | 26 => (8, 16),
            14 if (1..=32767).contains(&self.len) => (1, self.len),
            // RDB$FIELD_LENGTH excludes the VARCHAR byte count.
            37 if (1..=32765).contains(&self.len) => return Ok((2, self.len + 2)),
            kind => {
                return Err(format!(
                    "Unsupported record field {kind}, length {}",
                    self.len
                ))
            }
        };
        if width != self.len {
            return Err(format!(
                "Wrong field length {} for type {}",
                self.len, self.kind
            ));
        }
        Ok((align, width))
    }
}

fn slots<'a>(fields: &[Field], data: &'a [u8]) -> Result<Vec<Option<&'a [u8]>>> {
    let mut offset = fields.len().div_ceil(8);
    if data.len() < offset {
        return Err("Missing record null bitmap".into());
    }
    let mut result = Vec::with_capacity(fields.len());
    for (i, field) in fields.iter().enumerate() {
        let (alignment, width) = field.layout()?;
        let start = offset.next_multiple_of(alignment);
        offset = start + width;
        let bytes = data
            .get(start..offset)
            .ok_or_else(|| format!("Short record at field {i}"))?;
        // Even a NULL reserves its full, aligned storage.
        result.push((width != 0 && data[i / 8] & (1 << (i % 8)) == 0).then_some(bytes));
    }
    if data.len() != offset {
        return Err(format!(
            "Record length {} differs from format {offset}",
            data.len()
        ));
    }
    Ok(result)
}

fn bytea(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + 2 * bytes.len());
    s.push_str("\\x");
    for b in bytes {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

fn text(bytes: &[u8], charset: i32) -> Result<String> {
    if charset == 1 {
        return Ok(bytea(bytes));
    }
    if !matches!(charset, 0 | 2 | 3 | 4) {
        return Err(format!("Unsupported text character set {charset}"));
    }
    if bytes.contains(&0) {
        return Err("NUL in PostgreSQL text".into());
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|e| e.to_string())
}

fn scaled(n: i128, scale: i32) -> Result<String> {
    if !(-38..=0).contains(&scale) {
        return Err(format!("Invalid field scale {scale}"));
    }
    if scale == 0 {
        return Ok(n.to_string());
    }
    let places = (-scale) as usize;
    let mut s = format!("{:0width$}", n.unsigned_abs(), width = places + 1);
    s.insert(s.len() - places, '.');
    if n < 0 {
        s.insert(0, '-');
    }
    Ok(s)
}

// Each IEEE 754 densely packed decimal declet stores three decimal digits.
// The low bit of each digit stays fixed, bits 3..1 select the high-bit layout.
fn declet(x: u16) -> u16 {
    let (a, b, c) = ((x >> 7) & 7, (x >> 4) & 7, x & 7);
    let (h, m, l) = (8 | (a & 1), 8 | (b & 1), 8 | (c & 1));
    let (d2, d1, d0) = match (x >> 1) & 7 {
        0..=3 => (a, b, c),
        4 => (a, b, l),
        5 => (a, m, (b & 6) | (c & 1)),
        6 => (h, b, (a & 6) | (c & 1)),
        _ => match b >> 1 {
            0 => (h, m, (a & 6) | (c & 1)),
            1 => (h, (a & 6) | (b & 1), l),
            2 => (a, m, l),
            _ => (h, m, l),
        },
    };
    100 * d2 + 10 * d1 + d0
}

fn decfloat(bytes: &[u8]) -> String {
    let (groups, exponent_bits, bias) = if bytes.len() == 8 {
        (5, 8, 398)
    } else {
        (11, 12, 6176)
    };
    let mut buf = [0; 16];
    buf[..bytes.len()].copy_from_slice(bytes);
    let bits = u128::from_le_bytes(buf);
    let top = (bits >> (10 * groups + exponent_bits)) as u16;
    let sign = if top & 32 != 0 { "-" } else { "" };
    let (high, leading) = match top & 31 {
        31 => return "NaN".into(),
        30 => return format!("{sign}Infinity"),
        x @ 24..=29 => ((x >> 1) & 3, 8 + (x & 1)),
        x => (x >> 3, x & 7),
    };
    let low = (bits >> (10 * groups)) as i32 & ((1 << exponent_bits) - 1);
    let exponent = ((i32::from(high) << exponent_bits) | low) - bias;
    let mut coefficient = u128::from(leading);
    for i in (0..groups).rev() {
        coefficient = coefficient * 1000 + u128::from(declet((bits >> (i * 10)) as u16));
    }
    format!("{sign}{coefficient}E{exponent}")
}

// Convert the Firebird epoch (1858-11-17) using March-based Gregorian years.
fn date(days: i32) -> Result<String> {
    let days = i64::from(days) - 40587 + 719468;
    let era = days.div_euclid(146097);
    let d = days.rem_euclid(146097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let doy = d - (365 * y + y / 4 - y / 100);
    let m = (5 * doy + 2) / 153;
    let day = doy - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = era * 400 + y + i64::from(month < 3);
    if !(1..=9999).contains(&year) {
        return Err("Invalid Firebird date".into());
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

const DAY: i64 = 864_000_000;
fn time(ticks: i64) -> Result<String> {
    if !(0..DAY).contains(&ticks) {
        return Err("Invalid Firebird time".into());
    }
    let seconds = ticks / 10000;
    Ok(format!(
        "{:02}:{:02}:{:02}.{:04}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        ticks % 10000
    ))
}

fn time_tz(ticks: i64, zone: u16) -> Result<String> {
    if !(0..DAY).contains(&ticks) {
        return Err("Invalid Firebird time".into());
    }
    // Firebird stores UTC ticks. Fixed offset codes have a +1439 minute bias.
    // PostgreSQL TIMETZ has no region identifier. Preserve the UTC instant
    // for a named zone rather than guessing an offset for an implicit date.
    let mins = if zone <= 2878 {
        i64::from(zone) - 1439
    } else {
        0
    };
    if mins.abs() > 14 * 60 {
        return Err(format!("Invalid time zone offset {mins}"));
    }
    let local = time((ticks + mins * 600_000).rem_euclid(DAY))?;
    let sign = if mins < 0 { '-' } else { '+' };
    Ok(format!(
        "{local}{sign}{:02}:{:02}",
        mins.abs() / 60,
        mins.abs() % 60
    ))
}

// slots() checks every fixed width before a field reaches this function.
fn value(f: &Field, bytes: &[u8], blobs: &Blobs) -> Result<String> {
    macro_rules! read {
        ($ty:ty,$pos:expr) => {
            <$ty>::from_le_bytes(
                bytes[$pos..$pos + std::mem::size_of::<$ty>()]
                    .try_into()
                    .unwrap(),
            )
        };
    }
    match f.kind {
        7 => scaled(i128::from(read!(i16, 0)), f.scale),
        8 => scaled(i128::from(read!(i32, 0)), f.scale),
        16 => scaled(i128::from(read!(i64, 0)), f.scale),
        26 => scaled(read!(i128, 0), f.scale),
        10 => Ok(read!(f32, 0).to_string()),
        27 => Ok(read!(f64, 0).to_string()),
        24 | 25 => Ok(decfloat(bytes)),
        23 => match bytes[0] {
            0 => Ok("false".into()),
            1 => Ok("true".into()),
            _ => Err("Invalid boolean".into()),
        },
        12 => date(read!(i32, 0)),
        13 => time(i64::from(read!(u32, 0))),
        28 => time_tz(i64::from(read!(u32, 0)), read!(u16, 4)),
        35 | 29 => {
            let day = date(read!(i32, 0))?;
            let clock = time(i64::from(read!(u32, 4)))?;
            let zone = if f.kind == 29 { "+00:00" } else { "" };
            Ok(format!("{day} {clock}{zone}"))
        }
        14 => text(bytes, f.charset),
        37 => {
            let n = usize::from(read!(u16, 0));
            text(
                bytes.get(2..2 + n).ok_or("Invalid VARCHAR byte count")?,
                f.charset,
            )
        }
        261 => {
            let id = read!(u64, 0);
            let bytes = blobs.get(&id).ok_or_else(|| format!("Missing BLOB {id}"))?;
            if f.sub == 1 {
                text(bytes, f.charset)
            } else {
                Ok(bytea(bytes))
            }
        }
        _ => Err(format!("Unsupported field type {}", f.kind)),
    }
}

pub fn blob_ids(fields: &[Field], data: &[u8]) -> Result<Vec<Option<u64>>> {
    let slots = slots(fields, data)?;
    Ok(fields
        .iter()
        .zip(slots)
        .map(|(f, s)| {
            if f.kind == 261 {
                s.map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            } else {
                None
            }
        })
        .collect())
}

pub fn decode_selected(
    fields: &[Field],
    data: &[u8],
    blobs: &Blobs,
    indices: &[usize],
) -> Result<Values> {
    let slots = slots(fields, data)?;
    let mut result = vec![None; fields.len()];
    for &i in indices {
        let slot = slots
            .get(i)
            .ok_or_else(|| format!("Invalid field index {i}"))?;
        if let Some(b) = slot {
            result[i] = Some(value(&fields[i], b, blobs)?);
        }
    }
    Ok(result)
}

pub fn decode_keys(fields: &[Field], data: &[u8], indices: &[usize]) -> Result<Values> {
    decode_selected(fields, data, &Blobs::new(), indices)
}

pub fn decode(fields: &[Field], data: &[u8], blobs: &Blobs) -> Result<Values> {
    fields
        .iter()
        .zip(slots(fields, data)?)
        .map(|(f, b)| b.map(|s| value(f, s, blobs)).transpose())
        .collect()
}
