//! Firebird 5.0.4 native little-endian segments, protocol 1.
//! Layout references in https://github.com/FirebirdSQL/firebird/tree/v5.0.4/src/jrd/replication
//! are ChangeLog.h, Protocol.h and Replicator.{h,cpp}. Transaction state,
//! including open blobs, belongs to the consumer across segment boundaries.

use crate::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub seq: u64,
    pub guid: [u8; 16],
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub tx: u64,
    pub ops: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Start,
    Prepare,
    Commit,
    Rollback,
    /// tx=0 cleans up every unfinished transaction.
    Cleanup,
    Save,
    Release,
    Undo,
    Insert(String, Vec<u8>),
    Update(String, Vec<u8>, Vec<u8>),
    Delete(String, Vec<u8>),
    /// An overflow flush ended the block before the blob's zero terminator.
    BlobPart(u64, Vec<u8>),
    /// Final bytes, possibly empty. ID is raw little-endian ISC_QUAD as in a record.
    Blob(u64, Vec<u8>),
    Sql(String),
    Sequence(String, i64),
}

struct Reader<'a> {
    rest: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.rest.len() {
            return Err(format!(
                "byte {}: need {n} bytes, only {} remain",
                self.offset,
                self.rest.len()
            ));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        self.offset += n;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        bytes.copy_from_slice(self.take(N)?);
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn word(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn length(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.array()?) as usize)
    }

    fn long(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn atom(&mut self, atoms: &[&str]) -> Result<String> {
        let index = self.length()?;
        atoms.get(index).map(|s| s.to_string()).ok_or_else(|| {
            format!(
                "byte {}: undefined atom {index} ({} defined)",
                self.offset - 4,
                atoms.len()
            )
        })
    }

    fn text(&mut self, n: usize, charset: u8) -> Result<&'a str> {
        let pos = self.offset;
        let bytes = self.take(n)?;
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(format!("byte {pos}: empty or NUL-containing metadata"));
        }
        // NONE, UNICODE_FSS and UTF8 are safe here only for valid UTF-8 bytes.
        // For ASCII-compatible legacy encodings, never silently corrupt text.
        if !matches!(charset, 0 | 3 | 4) && !bytes.is_ascii() {
            return Err(format!("byte {pos}: unsupported SQL charset {charset}"));
        }
        std::str::from_utf8(bytes)
            .map_err(|e| format!("byte {}: invalid UTF-8", pos + e.valid_up_to()))
    }

    fn record(&mut self) -> Result<Vec<u8>> {
        let n = self.length()?;
        if n == 0 {
            return Err(format!("byte {}: empty row image", self.offset - 4));
        }
        Ok(self.take(n)?.to_vec())
    }

    fn blob(&mut self) -> Result<Op> {
        let id = self.long()?;
        let mut bytes = Vec::new();
        loop {
            let n = self.word()? as usize;
            if n == 0 {
                return Ok(Op::Blob(id, bytes));
            }
            bytes.extend_from_slice(self.take(n)?);
            if self.rest.is_empty() {
                return Ok(Op::BlobPart(id, bytes));
            }
        }
    }

    fn operations(&mut self, flags: u16, tx: u64) -> Result<Vec<Op>> {
        let start = self.offset;
        let mut atoms = Vec::new();
        let mut ops = Vec::new();
        while !self.rest.is_empty() {
            let pos = self.offset;
            let tag = self.byte()?;
            let op = match tag {
                1 if pos == start => Op::Start,
                2 if self.rest.is_empty() => Op::Prepare,
                3 if self.rest.is_empty() => Op::Commit,
                4 if self.rest.is_empty() => Op::Rollback,
                5 if pos == start && self.rest.is_empty() => Op::Cleanup,
                1..=5 => return Err(format!("byte {pos}: misplaced transaction marker {tag}")),
                6 => Op::Save,
                7 => Op::Release,
                8 => Op::Undo,
                9 => Op::Insert(self.atom(&atoms)?, self.record()?),
                10 => Op::Update(self.atom(&atoms)?, self.record()?, self.record()?),
                11 => Op::Delete(self.atom(&atoms)?, self.record()?),
                12 => self.blob()?,
                13 | 15 => {
                    let _owner = self.atom(&atoms)?;
                    let charset = if tag == 13 { 4 } else { self.byte()? };
                    let n = self.length()?;
                    Op::Sql(self.text(n, charset)?.to_owned())
                }
                14 => Op::Sequence(self.atom(&atoms)?, self.long()? as i64),
                16 => {
                    let n = self.byte()? as usize;
                    atoms.push(self.text(n, 4)?);
                    if self.rest.is_empty() {
                        return Err(format!("byte {pos}: dangling atom definition"));
                    }
                    continue;
                }
                _ => return Err(format!("byte {pos}: unknown operation tag {tag}")),
            };
            ops.push(op);
        }
        if ops.is_empty() || (tx == 0 && !matches!(ops.as_slice(), [Op::Cleanup])) {
            return Err(format!(
                "byte {start}: empty block or invalid transaction number"
            ));
        }
        if matches!(ops.first(), Some(Op::Start)) != (flags & 1 != 0) {
            return Err(format!("byte {start}: inconsistent begin flag"));
        }
        // Firebird's rollbackTransaction may flush pending generator values
        // without an explicit rollback tag if no earlier block was flushed.
        if flags == 3 && matches!(ops.last(), Some(Op::Sequence(..))) {
            ops.push(Op::Rollback);
        }
        let ended = matches!(ops.last(), Some(Op::Commit | Op::Rollback | Op::Cleanup));
        if ended != (flags & 2 != 0) {
            return Err(format!("byte {start}: inconsistent end flag"));
        }
        Ok(ops)
    }

    fn block(&mut self) -> Result<Block> {
        let tx = self.long()?;
        let protocol = self.word()?;
        let flags = self.word()?;
        let n = self.length()?;
        if protocol != 1 || flags & !3 != 0 {
            return Err(format!(
                "tx {tx}: unsupported protocol {protocol} or flags {flags:#x}"
            ));
        }
        let offset = self.offset;
        let mut body = Reader {
            rest: self.take(n)?,
            offset,
        };
        let ops = body
            .operations(flags, tx)
            .map_err(|e| format!("tx {tx}: {e}"))?;
        Ok(Block { tx, ops })
    }
}

/// Parse one sealed segment. Caller checks GUID and sequence against its
/// durable checkpoint. Version 1 has no checksum over the payload.
pub fn parse(bytes: &[u8]) -> Result<Segment> {
    let mut r = Reader {
        rest: bytes,
        offset: 0,
    };
    if r.take(12)? != b"FBCHANGELOG\0" {
        return Err("byte 0: invalid Firebird signature".into());
    }
    let version = r.word()?;
    if version != 1 {
        return Err(format!("byte 12: unsupported segment version {version}"));
    }
    let state = r.word()?;
    if !matches!(state, 2 | 3) {
        return Err(format!("byte 14: not a sealed segment (state {state})"));
    }
    let guid = r.array::<16>()?;
    let seq = r.long()?;
    let length = r.long()?;
    if guid == [0; 16] || seq == 0 {
        return Err(format!("byte 16: zero GUID or sequence ({seq})"));
    }
    if length != bytes.len() as u64 || r.rest.is_empty() {
        return Err(format!(
            "segment {seq} byte 40: invalid length {length}, file size {}",
            bytes.len()
        ));
    }
    let mut blocks = Vec::new();
    while !r.rest.is_empty() {
        let pos = r.offset;
        blocks.push(
            r.block()
                .map_err(|e| format!("segment {seq} block at byte {pos}: {e}"))?,
        );
    }
    Ok(Segment { seq, guid, blocks })
}
