//! Ordered Firebird 5 segment replay. The position is the NEXT block to read.
//! Partial transactions survive restart as validated, single-block segments.
use crate::{
    changes,
    wire::{self, Block, Op},
    Fb, Pg, Result,
};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(b.len() * 2);
    for byte in b {
        write!(out, "{byte:02x}").unwrap()
    }
    out
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return Err("Invalid block encoding".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
fn guid(b: &[u8; 16]) -> String {
    let mut id = *b;
    id[..4].reverse();
    id[4..6].reverse();
    id[6..8].reverse();
    hex(&id)
}
fn number(s: &Option<String>) -> Result<u64> {
    s.as_deref()
        .unwrap_or("")
        .trim()
        .parse::<u64>()
        .map_err(|e| e.to_string())
}
fn lock(p: &mut Pg) -> Result<()> {
    p.exec("set search_path=pg_catalog,public;set client_min_messages=warning;set statement_timeout='120s'")?;
    if p.query("select pg_try_advisory_lock(70515050)")?[0][0].as_deref() != Some("t") {
        return Err("Another writer is active".into());
    }
    Ok(())
}
const INIT:&str="create schema postfire;
 create table postfire.position(singleton boolean primary key check(singleton),guid text not null,seq bigint not null,block integer not null);
 create table postfire.receipts(seq bigint primary key,digest text not null);
 create table postfire.pending(tx bigint,seq bigint,block integer,body bytea not null,primary key(tx,seq,block));
 create table postfire.commits(seq bigint,block integer,tx bigint,ops bigint,primary key(seq,block));
 create table postfire.triggers(name text primary key,parent text not null);
 create table postfire.layout(rel oid,att integer,slot integer not null,kind int,sub int,scale int,len int,charset int,primary key(rel,att));
 create table postfire.owned(name text primary key,rel oid unique not null);";
pub fn initialize(f: &mut Fb, p: &mut Pg, seq: u64) -> Result<()> {
    if seq == 0 {
        return Err("Expected first segment >= 1".into());
    }
    let guid = f.query("select mon$guid from mon$database")?[0][0]
        .as_deref()
        .unwrap_or("")
        .trim()
        .replace(['{', '}', '-'], "")
        .to_ascii_lowercase();
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid source GUID".into());
    }
    p.exec(INIT)?;
    p.exec(&format!(
        "insert into postfire.position values(true,'{guid}',{seq},0)"
    ))?;
    changes::seed(f, p)?;
    Ok(())
}
fn fragment(bytes: &[u8], start: usize) -> Result<(Vec<u8>, usize)> {
    let size = u32::from_le_bytes(
        bytes
            .get(start + 12..start + 16)
            .ok_or("Missing block length")?
            .try_into()
            .unwrap(),
    ) as usize;
    let end = start + 16 + size;
    let mut raw = bytes[..48].to_vec();
    raw.extend_from_slice(bytes.get(start..end).ok_or("Invalid block size")?);
    raw[40..48].copy_from_slice(&((16 + 48 + size) as u64).to_le_bytes());
    Ok((raw, end))
}
fn apply_block(p: &mut Pg, b: &Block, seq: u64, i: usize, part: &[u8]) -> Result<bool> {
    let tx = b.tx;
    let delete = format!("delete from postfire.pending where tx={tx}");
    if matches!(b.ops.last(), Some(Op::Cleanup)) {
        if tx == 0 {
            p.exec("delete from postfire.pending")?
        } else {
            p.exec(&delete)?
        }
        return Ok(false);
    }
    let starts = matches!(b.ops.first(), Some(Op::Start));
    let commit = matches!(b.ops.last(), Some(Op::Commit));
    for op in &b.ops {
        if let Op::Sequence(name, n) = op {
            changes::sequence(p, name, *n)?
        }
    }
    if !starts && b.ops.iter().all(|o| matches!(o, Op::Sequence(..))) {
        return Ok(false);
    }
    if matches!(b.ops.last(), Some(Op::Rollback)) {
        p.exec(&delete)?;
        return Ok(false);
    }
    let mut ops = vec![];
    if !starts {
        let parts = p.query(&format!(
            "select encode(body,'hex') from postfire.pending where tx={tx} order by seq,block"
        ))?;
        if parts.is_empty() {
            return Err(format!("Missing start of transaction {tx}"));
        }
        if commit {
            for part in parts {
                let s = wire::parse(&unhex(part[0].as_ref().unwrap())?)?;
                if s.blocks.len() != 1 || s.blocks[0].tx != tx {
                    return Err("Inconsistent pending transaction".into());
                }
                ops.extend(s.blocks.into_iter().next().unwrap().ops);
            }
        }
    } else if !p
        .query(&format!(
            "select 1 from postfire.pending where tx={tx} limit 1"
        ))?
        .is_empty()
    {
        return Err(format!("Duplicate transaction start {tx}"));
    }
    if !commit {
        p.exec(&format!(
            "insert into postfire.pending values({tx},{seq},{i},decode('{}','hex'))",
            hex(part)
        ))?;
        return Ok(false);
    }
    ops.extend(b.ops.clone());
    let count = changes::apply(p, ops)?;
    if !starts {
        p.exec(&delete)?
    }
    p.exec(&format!(
        "insert into postfire.commits values({seq},{i},{tx},{count})"
    ))?;
    Ok(true)
}

pub fn one(p: &mut Pg, bytes: &[u8], filename_seq: u64) -> Result<()> {
    let segment = wire::parse(bytes)?;
    let seq = segment.seq;
    if seq != filename_seq {
        return Err("Sequence/filename mismatch".into());
    }
    let pos = p
        .query("select guid,seq,block from postfire.position")?
        .pop()
        .ok_or("Missing replay position")?;
    if pos[0].as_deref() != Some(&guid(&segment.guid)) {
        return Err("Foreign database GUID".into());
    }
    let next = number(&pos[1])?;
    if seq > next {
        return Err(format!("Expected segment {next}, received {seq}"));
    }
    let digest = p.query(&format!(
        "select encode(sha256(decode('{}','hex')),'hex')",
        hex(bytes)
    ))?[0][0]
        .clone()
        .unwrap();
    let old = p.query(&format!(
        "select digest from postfire.receipts where seq={seq}"
    ))?;
    if let Some(r) = old.first() {
        if r[0].as_ref() != Some(&digest) {
            return Err("Segment changed since receipt".into());
        }
    }
    if seq < next {
        if old.is_empty() {
            return Err("Unverified segment before initial replay position".into());
        }
        return Ok(());
    }
    let resume = number(&pos[2])? as usize;
    if resume > segment.blocks.len() {
        return Err("Invalid resume position".into());
    }
    let mut start = 48;
    for (i, b) in segment.blocks.iter().enumerate() {
        let (part, end) = fragment(bytes, start)?;
        start = end;
        if i < resume {
            continue;
        }
        // Firebird logs all trigger and cascading FK effects as row changes.
        // Suppress origin triggers for this transaction only, retaining ALWAYS audit triggers.
        p.exec("begin; set local session_replication_role = replica")?;
        if i == 0 {
            p.exec(&format!(
                "insert into postfire.receipts values({seq},'{digest}')"
            ))?
        }
        apply_block(p, b, seq, i, &part)
            .map_err(|e| format!("block {i} transaction {}: {e}", b.tx))?;
        p.exec(&format!("update postfire.position set block={}", i + 1))?;

        p.exec("commit")?;
    }
    p.exec("begin")?;
    if segment.blocks.is_empty() {
        p.exec(&format!(
            "insert into postfire.receipts values({seq},'{digest}')"
        ))?
    }
    p.exec(&format!(
        "update postfire.position set seq=seq+1,block=0;commit"
    ))?;
    Ok(())
}
fn process(p: &mut Pg, dir: &Path, archive: &Path) -> Result<()> {
    let mut files = vec![];
    for item in fs::read_dir(dir).map_err(io)? {
        let item = item.map_err(io)?;
        let filename = item.file_name();
        let Some((_, suffix)) = filename.to_str().and_then(|n| n.rsplit_once(".journal-")) else {
            continue;
        };
        if suffix.ends_with(".tmp") || !item.file_type().map_err(io)?.is_file() {
            continue;
        }
        files.push((
            suffix.parse::<u64>().map_err(|e| e.to_string())?,
            item.path(),
        ));
    }
    files.sort();
    for (seq, path) in files {
        if crate::stopping() {
            break;
        }
        let now = Instant::now();
        let data = fs::read(&path).map_err(io)?;
        one(p, &data, seq).map_err(|e| format!("{}: {e}", path.display()))?;
        crate::journal::archive(&path, seq, archive)?;
        println!(
            "Replayed segment {seq}, {} bytes, {} ms",
            data.len(),
            now.elapsed().as_millis()
        );
    }
    Ok(())
}
#[derive(PartialEq)]
struct Replay {
    input: std::path::PathBuf,
    archive: std::path::PathBuf,
    pg: String,
}
impl Replay {
    fn settings(config: crate::Config) -> Result<Self> {
        let dir = |key| fs::canonicalize(config.required(key)?).map_err(|e| format!("{key}: {e}"));
        let input = dir("POSTFIRE_INBOX")?;
        let archive = dir("POSTFIRE_ARCHIVE")?;
        if !input.is_dir()
            || !archive.is_dir()
            || input.starts_with(&archive)
            || archive.starts_with(&input)
        {
            return Err("Use two separate directories".into());
        }
        Ok(Self {
            input,
            archive,
            pg: config.required("POSTFIRE_PG")?,
        })
    }
    fn connect(&self) -> Result<Pg> {
        let mut p = Pg::open(&self.pg)?;
        lock(&mut p)?;
        Ok(p)
    }
}
pub fn run(path: &str, config: crate::Config, daemon: bool) -> Result<()> {
    crate::install_stop_handler();
    let mut current = Replay::settings(config)?;
    let mut p = current.connect()?;
    loop {
        process(&mut p, &current.input, &current.archive)?;
        if !daemon || crate::stopping() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
        if crate::stopping() {
            return Ok(());
        }
        let next = Replay::settings(crate::Config::load(path)?)?;
        if next != current {
            if next.pg != current.pg {
                // Release the session advisory lock before reconnecting to the same database.
                drop(p);
                p = next.connect()?;
            }
            current = next;
            eprintln!("Replay configuration reloaded");
        }
    }
}
