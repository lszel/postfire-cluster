use crate::{Fb, Pg, Result, Rows};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
pub(crate) fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
pub(crate) fn value(v: &Option<String>) -> String {
    v.as_deref().map(lit).unwrap_or_else(|| "NULL".into())
}
pub(crate) fn name(s: &str) -> Result<String> {
    if s.len() > 63 {
        return Err(format!("PostgreSQL identifier exceeds 63 bytes: {s}"));
    }
    Ok(if s == s.to_uppercase() {
        s.to_lowercase()
    } else {
        s.into()
    })
}
#[derive(PartialEq, Eq)]
struct Column {
    id: String,
    src: String,
    dst: String,
    ty: String,
    required: bool,
    key: bool,
    blob: bool,
}
#[derive(PartialEq, Eq)]
struct Table {
    id: String,
    src: String,
    dst: String,
    cols: Vec<Column>,
}
fn ty(
    kind: &str,
    sub: &str,
    precision: &str,
    scale: &str,
    len: &str,
    charset: &str,
) -> Result<String> {
    Ok(match kind {
        "7" | "8" | "16" | "26" if matches!(sub, "1" | "2") => {
            format!("numeric({precision},{})", scale.trim_start_matches('-'))
        }
        "7" => "smallint".into(),
        "8" => "integer".into(),
        "16" => "bigint".into(),
        "26" => "numeric(39,0)".into(),
        "10" => "real".into(),
        "27" => "double precision".into(),
        "24" | "25" => "numeric".into(),
        "12" => "date".into(),
        "13" => "time without time zone".into(),
        "35" => "timestamp without time zone".into(),
        "28" => "time with time zone".into(),
        "29" => "timestamp with time zone".into(),
        "23" => "boolean".into(),
        "14" | "37" if charset == "1" => "bytea".into(),
        "14" => format!("character({len})"),
        "37" => format!("character varying({len})"),
        "261" if sub == "1" => "text".into(),
        "261" => "bytea".into(),
        _ => return Err(format!("Unsupported Firebird type {kind}")),
    })
}
fn schema(f: &mut Fb) -> Result<Vec<Table>> {
    let mut tables = BTreeMap::new();
    for row in f.query("select r.rdb$relation_id, trim(trailing from r.rdb$relation_name),
 x.rdb$field_id,trim(trailing from x.rdb$field_name),d.rdb$field_type,d.rdb$field_sub_type,
 d.rdb$field_precision,d.rdb$field_scale,d.rdb$character_length,d.rdb$character_set_id,
 coalesce(x.rdb$null_flag,d.rdb$null_flag,0),d.rdb$dimensions,
 (select count(*) from rdb$relation_constraints k join rdb$index_segments s on s.rdb$index_name=k.rdb$index_name
 where k.rdb$relation_name=r.rdb$relation_name and k.rdb$constraint_type='PRIMARY KEY' and s.rdb$field_name=x.rdb$field_name)
 from rdb$relations r join rdb$relation_fields x on x.rdb$relation_name=r.rdb$relation_name
 join rdb$fields d on d.rdb$field_name=x.rdb$field_source
 where coalesce(r.rdb$system_flag,0)=0 and r.rdb$relation_type=0
 order by r.rdb$relation_id,x.rdb$field_position")?{
 let a=|i:usize|row[i].as_deref().unwrap_or("").trim();
 if !matches!(a(11),""|"0"){return Err("Firebird arrays not supported".into())}
 let t=tables.entry(a(0).parse::<u32>().map_err(|e|e.to_string())?).or_insert(Table{id:a(0).into(),src:a(1).into(),dst:name(a(1))?,cols:vec![]});
 t.cols.push(Column{id:a(2).into(),src:a(3).into(),dst:name(a(3))?,ty:ty(a(4),a(5),a(6),a(7),a(8),a(9))?,required:a(10)=="1",key:a(12)=="1",blob:a(4)=="261"});
 }
    let mut names = BTreeSet::new();
    for t in tables.values() {
        if !names.insert(&t.dst) {
            return Err("Case-folding collision".into());
        }
    }
    Ok(tables.into_values().collect())
}
fn object(t: &Table) -> String {
    format!("public.{}", q(&t.dst))
}
fn columns(t: &Table) -> String {
    t.cols
        .iter()
        .map(|c| q(&c.dst))
        .collect::<Vec<_>>()
        .join(",")
}
fn keys(t: &Table) -> Vec<String> {
    t.cols.iter().filter(|c| c.key).map(|c| q(&c.dst)).collect()
}
fn ddl(t: &Table) -> String {
    let mut defs = t
        .cols
        .iter()
        .map(|c| {
            format!(
                "{} {} {}",
                q(&c.dst),
                c.ty,
                if c.required { "not null" } else { "" }
            )
        })
        .collect::<Vec<_>>();
    let pk = keys(t);
    if !pk.is_empty() {
        defs.push(format!("primary key ({})", pk.join(",")))
    }
    defs.join(",")
}
fn actual(p: &mut Pg, t: &Table) -> Result<Rows> {
    p.query(&format!("select a.attname,format_type(a.atttypid,a.atttypmod),a.attnotnull from pg_catalog.pg_attribute a where a.attrelid=to_regclass({}) and a.attnum>0 and not a.attisdropped order by a.attnum",lit(&object(t))))
}
fn compatible(c: &Column, old: &str) -> bool {
    c.ty == old || (c.ty == "numeric" && old == "numeric(39,0)")
}
fn validate(p: &mut Pg, t: &Table) -> Result<()> {
    let fields = actual(p, t)?;
    if fields.len() != t.cols.len() {
        return Err(format!("Column count differs: {}", t.dst));
    }
    for c in &t.cols {
        let r = fields
            .iter()
            .find(|r| r[0].as_ref() == Some(&c.dst))
            .ok_or_else(|| format!("Missing {}.{}", t.dst, c.dst))?;
        if !compatible(c, r[1].as_deref().unwrap()) || c.required != (r[2].as_deref() == Some("t"))
        {
            return Err(format!(
                "Type/nullability mismatch {}.{}: {:?}, expected {} {}",
                t.dst, c.dst, r, c.ty, c.required
            ));
        }
    }
    Ok(())
}
fn read_rows(f: &mut Fb, t: &Table) -> Result<Rows> {
    // Small BLOBs can travel inline instead of requiring a network round trip per cell.
    let mut projection = Vec::new();
    let mut inline = 0;
    for c in &t.cols {
        let field = q(&c.src);
        if c.blob && inline < 2 {
            let size = f.query(&format!(
                "select coalesce(max(octet_length({field})),0) from {}",
                q(&t.src)
            ))?;
            let max = size[0][0]
                .as_deref()
                .unwrap_or("")
                .trim()
                .parse::<usize>()
                .map_err(|e| e.to_string())?;
            if max <= 1024 {
                let charset = if c.ty == "text" { "utf8" } else { "octets" };
                projection.push(format!(
                    "cast({field} as varchar(1024) character set {charset})"
                ));
                inline += 1;
                continue;
            }
        }
        projection.push(field);
    }
    let src = projection.join(",");
    f.query(&format!("select {src} from {}", q(&t.src)))
}

pub fn compare_firebirds(config: &crate::Config) -> Result<()> {
    let mut primary = Fb::open(config, "POSTFIRE_FB_DSN")?;
    let mut replica = Fb::open(config, "POSTFIRE_REPLICA_DSN")?;
    let guid = "select mon$guid from mon$database";
    if primary.query(guid)? != replica.query(guid)? {
        return Err("Replica GUID differs".into());
    }
    let tables = schema(&mut primary)?;
    if tables.is_empty() || tables != schema(&mut replica)? {
        return Err("Firebird catalogs differ".into());
    }
    for t in tables {
        let mut a = read_rows(&mut primary, &t)?;
        let mut b = read_rows(&mut replica, &t)?;
        a.sort_unstable();
        b.sort_unstable();
        if a != b {
            return Err(format!("Firebird rows differ: {}", t.src));
        }
        println!("{}: {} matching rows", t.src, a.len());
    }
    Ok(())
}

fn stage(f: &mut Fb, p: &mut Pg, t: &Table) -> Result<String> {
    let tmp = format!("pf_stage_{}", t.id);
    p.exec(&format!(
        "create temp table {tmp} ({}) on commit drop",
        ddl(t)
    ))?;
    let rows = read_rows(f, t)?;
    for chunk in rows.chunks(250) {
        let vals = chunk
            .iter()
            .map(|row| format!("({})", row.iter().map(value).collect::<Vec<_>>().join(",")))
            .collect::<Vec<_>>()
            .join(",");
        p.exec(&format!("insert into pg_temp.{tmp} values {vals}"))
            .map_err(|e| format!("{}: {e}", t.dst))?;
    }
    Ok(format!("pg_temp.{tmp}"))
}
fn different(p: &mut Pg, t: &Table, tmp: &str) -> Result<bool> {
    let cols = columns(t);
    let obj = object(t);
    Ok(!p.query(&format!("(select {cols} from {obj} except all select * from {tmp}) union all (select * from {tmp} except all select {cols} from {obj}) limit 1"))?.is_empty())
}

// Initial loading belongs to the external migration tool. Only register existing targets.
fn check_target(p: &mut Pg, t: &Table) -> Result<()> {
    let rel = lit(&object(t));
    if p.query(&format!(
        "select 1 from pg_catalog.pg_class where oid=to_regclass({rel}) and relkind in ('r','p')"
    ))?
    .is_empty()
    {
        return Err(format!("Missing target table {}", object(t)));
    }
    p.exec(&format!("lock table {} in access share mode", object(t)))?;
    validate(p, t)?;
    let expected: BTreeSet<_> = t
        .cols
        .iter()
        .filter(|c| c.key)
        .map(|c| c.dst.clone())
        .collect();
    if expected.is_empty() {
        return Err(format!("No primary key for {}", t.dst));
    }
    let actual:BTreeSet<_>=p.query(&format!("select a.attname from pg_catalog.pg_constraint k join pg_catalog.pg_attribute a on a.attrelid=k.conrelid and a.attnum=any(k.conkey) where k.conrelid=to_regclass({rel}) and k.contype='p'"))?.into_iter().filter_map(|row|row[0].clone()).collect();
    if actual != expected {
        return Err(format!("Primary key mismatch: {}", t.dst));
    }
    Ok(())
}

pub fn init(config: &crate::Config, first: u64) -> Result<()> {
    let mut p = Pg::open(&config.required("POSTFIRE_PG")?)?;
    p.exec("begin; set local search_path=pg_catalog,public")?;
    if p.query("select pg_try_advisory_xact_lock(70515050)")?[0][0].as_deref() != Some("t") {
        return Err("Another writer is active".into());
    }
    if p.query("select to_regnamespace('postfire')")?[0][0].is_some() {
        return Err("Schema postfire already exists; refusing to reset replay state".into());
    }
    let mut f = Fb::open(config, "POSTFIRE_FB_DSN")?;
    let tables = schema(&mut f)?;
    if tables.is_empty() {
        return Err("Refusing empty source catalog".into());
    }
    for t in &tables {
        check_target(&mut p, t)?;
    }
    crate::engine::initialize(&mut f, &mut p, first)?;
    p.exec("commit")?;
    println!("Registered {} tables, next segment {first}", tables.len());
    Ok(())
}

pub fn verify(config: &crate::Config) -> Result<()> {
    let mut f = Fb::open(config, "POSTFIRE_FB_DSN")?;
    let mut p = Pg::open(&config.required("POSTFIRE_PG")?)?;
    p.exec("begin isolation level repeatable read")?;
    let tables = schema(&mut f)?;
    if tables.is_empty() {
        return Err("Refusing empty source catalog".into());
    }
    for t in &tables {
        validate(&mut p, t)?;
        let tmp = stage(&mut f, &mut p, t)?;
        if different(&mut p, t, &tmp)? {
            return Err(format!("Rows differ: {}", t.dst));
        }
        p.exec(&format!("drop table {tmp}"))?;
    }
    p.exec("commit")?;
    println!("{} tables matched", tables.len());
    Ok(())
}
