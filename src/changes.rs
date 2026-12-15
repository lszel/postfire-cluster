//! Decode with the catalog version at this commit, never today's Firebird schema.
use crate::sync::{lit, name, q, value};
use crate::{
    record::{self, Field},
    wire::Op,
    Fb, Pg, Result,
};
use std::collections::{BTreeMap, BTreeSet};
fn target(n: &str) -> String {
    format!("public.{}", q(n))
}
fn id(p: &mut Pg, n: &str) -> Result<String> {
    p.query(&format!("select to_regclass({})::oid", lit(&target(n))))?[0][0]
        .clone()
        .ok_or_else(|| format!("Missing object {n}"))
}
fn owned(p: &mut Pg, n: &str) -> Result<String> {
    let oid = id(p, n)?;
    if p.query(&format!(
        "select 1 from postfire.owned where name={} and rel={oid}",
        lit(n)
    ))?
    .is_empty()
    {
        return Err(format!("Unmanaged or replaced object {n}"));
    }
    Ok(oid)
}
fn register(p: &mut Pg, n: &str) -> Result<()> {
    let oid = id(p, n)?;
    p.exec(&format!(
        "insert into postfire.owned values({},{oid})",
        lit(n)
    ))
}
fn save_layout(
    p: &mut Pg,
    table: &str,
    col: &str,
    field: Field,
    source_slot: Option<usize>,
) -> Result<()> {
    let oid = owned(p, table)?;
    let att=p.query(&format!("select attnum from pg_attribute where attrelid={oid} and not attisdropped and attname={}",lit(col)))?.first().and_then(|r|r[0].clone()).ok_or_else(||format!("Missing column {table}.{col}"))?;
    let slot=source_slot.map(|n|n.to_string()).unwrap_or_else(||format!("coalesce((select slot from postfire.layout where rel={oid} and att={att}), (select coalesce(max(slot),-1)+1 from postfire.layout where rel={oid}))"));
    p.exec(&format!("insert into postfire.layout(rel,att,kind,sub,scale,len,charset,slot) values({oid},{att},{},{},{},{},{},{slot}) on conflict(rel,att) do update set kind=excluded.kind,sub=excluded.sub,scale=excluded.scale,len=excluded.len,charset=excluded.charset",field.kind,field.sub,field.scale,field.len,field.charset))
}
pub fn seed(f: &mut Fb, p: &mut Pg) -> Result<()> {
    let mut seen = BTreeSet::new();
    for r in f.query("select trim(trailing from x.rdb$relation_name),trim(trailing from x.rdb$field_name),
 x.rdb$field_id,d.rdb$field_type,d.rdb$field_sub_type,d.rdb$field_scale,d.rdb$field_length,d.rdb$character_set_id,d.rdb$computed_blr
 from rdb$relations r join rdb$relation_fields x on x.rdb$relation_name=r.rdb$relation_name join rdb$fields d on d.rdb$field_name=x.rdb$field_source
 where coalesce(r.rdb$system_flag,0)=0 and r.rdb$relation_type=0 order by 1,3")?{
 let n=|i:usize|r[i].as_deref().unwrap_or("0").trim().parse::<i32>().map_err(|e|e.to_string());
 let table=name(r[0].as_ref().unwrap())?;
 if r[8].is_some(){return Err(format!("Unsupported computed field in {table}"))}
 if seen.insert(table.clone()){register(p,&table)?}
 save_layout(p,&table,&name(r[1].as_ref().unwrap())?,Field{kind:n(3)?,sub:n(4)?,scale:n(5)?,len:n(6)? as usize,charset:n(7)?},Some(n(2)? as usize))?;
 }
    Ok(())
}
pub fn ddl(p: &mut Pg, sql: &str) -> Result<()> {
    let (action, class, n) = crate::ddl::target(sql)?;
    let trigger = class == "trigger";
    let mut parent = crate::ddl::parent(sql)?;
    if trigger && action != "create" {
        parent = Some(
            p.query(&format!(
                "select parent from postfire.triggers where name={}",
                lit(&n)
            ))?
            .first()
            .and_then(|r| r[0].clone())
            .ok_or("Unknown trigger")?,
        );
    }
    if let Some(t) = &parent {
        let rel = owned(p, t)?;
        if trigger && action != "create" {
            let fun = lit(&format!("{}()", target(&format!("_pf_tr_{n}"))));
            let check=p.query(&format!("select 1 from pg_trigger where tgrelid={rel} and tgname={} and tgfoid=to_regprocedure({fun}) and not tgisinternal",lit(&n)))?;
            if check.len() != 1 {
                return Err(format!("Missing or replaced trigger {n}"));
            }
        }
    }
    let mut old = None;
    if !trigger && action != "create" {
        old = Some(owned(p, &n)?);
    }
    let stmts = if trigger && action != "create" {
        crate::ddl::translate_trigger(sql, parent.as_ref().unwrap())?
    } else {
        crate::ddl::translate(sql)?
    };
    for s in stmts {
        p.exec(&s)?
    }
    if trigger {
        if action == "create" {
            p.exec(&format!(
                "insert into postfire.triggers values({},{})",
                lit(&n),
                lit(&parent.ok_or("Missing trigger parent")?)
            ))?
        }
        if action == "drop" {
            p.exec(&format!(
                "delete from postfire.triggers where name={}",
                lit(&n)
            ))?
        }
        return Ok(());
    }
    if action == "create" {
        register(p, &n)?
    }
    if action == "drop" {
        let oid = old.ok_or("No target oid")?;
        p.exec(&format!("delete from postfire.layout where rel={oid}; delete from postfire.owned where rel={oid}; delete from postfire.triggers where parent={}",lit(&n)))?;
        return Ok(());
    }
    for (t, c, f) in crate::ddl::layouts(sql)? {
        save_layout(p, &t, &c, f, None)?
    }
    Ok(())
}
pub fn sequence(p: &mut Pg, n: &str, num: i64) -> Result<()> {
    let n = name(n)?;
    if n.starts_with("rdb$") {
        return Err(format!("Unmapped system sequence {n}"));
    }
    owned(p, &n)?;
    let step = p
        .query(&format!(
            "select seqincrement from pg_sequence where seqrelid=to_regclass({})",
            lit(&target(&n))
        ))?
        .first()
        .and_then(|r| r[0].as_deref())
        .ok_or("Unknown sequence increment")?
        .parse::<i64>()
        .map_err(|e| e.to_string())?;
    let next = num.checked_add(step).ok_or("Sequence overflow")?;
    p.exec(&format!(
        "alter sequence {} restart with {next}",
        target(&n)
    ))
}
struct Schema {
    fields: Vec<Field>,
    names: Vec<String>,
    keys: Vec<usize>,
    table: String,
}
fn schema(p: &mut Pg, n: &str) -> Result<Schema> {
    let name = name(n)?;
    let oid = owned(p, &name)?;
    let mut s = Schema {
        fields: vec![],
        names: vec![],
        keys: vec![],
        table: target(&name),
    };
    for r in p.query(&format!("select l.slot,a.attname,l.kind,l.sub,l.scale,l.len,l.charset,
 exists(select from pg_index i where i.indrelid=a.attrelid and i.indisprimary and a.attnum=any(i.indkey))
 from postfire.layout l left join pg_attribute a on a.attrelid=l.rel and a.attnum=l.att and not a.attisdropped where l.rel={oid} order by l.slot"))?{
 let num=|i:usize|r[i].as_deref().unwrap_or("").parse::<i32>().map_err(|e|e.to_string());
 let slot=usize::try_from(num(0)?).map_err(|e|e.to_string())?;
 if slot>=32768{return Err("Field index out of range".into())}
 s.fields.resize(slot+1,Field::default());s.names.resize(slot+1,String::new());
 if let Some(col)=&r[1]{
 s.names[slot]=q(col);
 s.fields[slot]=Field{kind:num(2)?,sub:num(3)?,scale:num(4)?,len:num(5)? as usize,charset:num(6)?};
 if r[7].as_deref()==Some("t"){s.keys.push(slot)}
 }
 }
    if s.fields.is_empty() {
        return Err(format!("No layout for {n}"));
    }
    Ok(s)
}
type Blobs = BTreeMap<u64, Vec<u8>>;
fn dml(
    p: &mut Pg,
    s: &Schema,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    blobs: &Blobs,
) -> Result<()> {
    let fields = &s.fields;
    let table = &s.table;
    let pred = if let Some(row) = old {
        if s.keys.is_empty() {
            return Err(format!("No primary key for {table}"));
        }
        let keys = record::decode_keys(fields, row, &s.keys)?;
        s.keys
            .iter()
            .map(|&i| format!("{}={}", s.names[i], value(&keys[i])))
            .collect::<Vec<_>>()
            .join(" and ")
    } else {
        String::new()
    };
    let sql = if let Some(row) = new {
        let mut indices = (0..fields.len())
            .filter(|&i| fields[i].kind != 0)
            .collect::<Vec<_>>();
        if let Some(prev) = old {
            let a = record::blob_ids(fields, prev)?;
            let b = record::blob_ids(fields, row)?;
            indices
                .retain(|&i| b[i].is_none() || b[i] != a[i] || blobs.contains_key(&b[i].unwrap()));
            let values = record::decode_selected(fields, row, blobs, &indices)?;
            let set = indices
                .iter()
                .map(|&i| format!("{}={}", s.names[i], value(&values[i])))
                .collect::<Vec<_>>()
                .join(",");
            format!("update {table} set {set} where {pred}")
        } else {
            let values = record::decode(fields, row, blobs)?;
            let cols = indices
                .iter()
                .map(|&i| s.names[i].clone())
                .collect::<Vec<_>>()
                .join(",");
            let vals = indices
                .iter()
                .map(|&i| value(&values[i]))
                .collect::<Vec<_>>()
                .join(",");
            format!("insert into {table} ({cols}) overriding system value values ({vals})")
        }
    } else {
        format!("delete from {table} where {pred}")
    };
    if p.query(&format!("{sql} returning 1"))?.len() != 1 {
        return Err(format!("Expected one affected row in {table}"));
    }
    Ok(())
}
pub fn apply(p: &mut Pg, ops: Vec<Op>) -> Result<usize> {
    let mut effects = vec![];
    let mut marks = vec![];
    for op in ops {
        match op {
            Op::Save => marks.push(effects.len()),
            Op::Release => {
                marks.pop().ok_or("Missing savepoint")?;
            }
            Op::Undo => effects.truncate(marks.pop().ok_or("Missing rollback point")?),
            Op::Start | Op::Prepare | Op::Commit | Op::Sequence(..) => (),
            Op::Rollback | Op::Cleanup => return Err("Unexpected transaction end".into()),
            _ => effects.push(op),
        }
    }
    let mut blobs = Blobs::new();
    let mut partial = BTreeSet::new();
    let mut schemas = BTreeMap::new();
    let mut count = 0;
    for op in effects {
        match &op {
            Op::BlobPart(id, bytes) | Op::Blob(id, bytes) => {
                blobs.entry(*id).or_default().extend(bytes);
                if matches!(op, Op::BlobPart(..)) {
                    partial.insert(*id);
                } else {
                    partial.remove(id);
                }
                continue;
            }
            Op::Sql(sql) => {
                ddl(p, sql)?;
                schemas.clear();
            }
            Op::Insert(n, _) | Op::Update(n, ..) | Op::Delete(n, _) => {
                if !partial.is_empty() {
                    return Err("Incomplete BLOB".into());
                }
                if !schemas.contains_key(n) {
                    schemas.insert(n.clone(), schema(p, n)?);
                }
                let s = &schemas[n];
                match &op {
                    Op::Insert(_, r) => dml(p, s, None, Some(r), &blobs)?,
                    Op::Update(_, a, b) => dml(p, s, Some(a), Some(b), &blobs)?,
                    Op::Delete(_, r) => dml(p, s, Some(r), None, &blobs)?,
                    _ => unreachable!(),
                }
            }
            _ => return Err("Unexpected operation".into()),
        }
        count += 1;
    }
    if !partial.is_empty() {
        return Err("Incomplete BLOB".into());
    }
    Ok(count)
}
