//! Parse a deliberately restricted subset of Firebird DDL. SQL is rendered
//! from typed productions only. Never pass an unparsed fragment to PostgreSQL.
use crate::{record::Field, Result};

type Layout = (String, String, Field);

pub fn translate(sql: &str) -> Result<Vec<String>> {
    Ok(parse(sql)?.0)
}

pub fn layouts(sql: &str) -> Result<Vec<Layout>> {
    Ok(parse(sql)?.1)
}

/// Identification used by the target ownership guard, not an authorization
/// to execute the statement. Call translate() before changing the registry.
pub fn target(sql: &str) -> Result<(String, String, String)> {
    let mut p = Parser::new(sql)?;
    let mut action = p.next()?;
    if !matches!(action.as_str(), "create" | "alter" | "drop") {
        return Err("Not a supported DDL action".into());
    }
    if action == "create" && p.take("or") {
        p.expect("alter")?;
        action = "replace".into();
    }
    if action == "create" {
        p.take("unique");
        if matches!(p.peek(), "asc" | "desc" | "ascending" | "descending") {
            p.next()?;
        }
    }
    let kind = match p.next()?.as_str() {
        "generator" | "sequence" => "sequence",
        "table" => "table",
        "index" => "index",
        "view" => "view",
        "trigger" => "trigger",
        _ => return Err("Unknown DDL object".into()),
    };
    Ok((action, kind.into(), p.relation()?))
}

pub fn parent(sql: &str) -> Result<Option<String>> {
    let (action, kind, _) = target(sql)?;
    if !matches!(action.as_str(), "create" | "replace")
        || !matches!(kind.as_str(), "index" | "trigger")
    {
        return Ok(None);
    }
    let mut p = Parser::new(sql)?;
    p.statement()?;
    p.finish()?;
    Ok(p.parent)
}

/// Firebird ALTER and DROP TRIGGER use a database-wide trigger name. The
/// caller must supply the previously registered, identity-checked PG table.
pub fn translate_trigger(sql: &str, table: &str) -> Result<Vec<String>> {
    let (action, kind, name) = target(sql)?;
    if kind != "trigger" || table.is_empty() || table.len() > 63 || table.contains('\0') {
        return Err("Invalid trigger or parent".into());
    }
    let mut p = Parser::new(sql)?;
    p.next()?;
    if action == "replace" {
        p.expect("or")?;
        p.expect("alter")?;
    }
    p.expect("trigger")?;
    let result = if action == "drop" {
        p.relation()?;
        vec![
            format!("drop trigger {} on {}", q(&name), object(table)),
            format!("drop function {}()", trigger_function(&name)?),
        ]
    } else {
        p.trigger(Some(table), action != "create")?
    };
    p.finish()?;
    Ok(result)
}

fn trigger_function(name: &str) -> Result<String> {
    let f = format!("_pf_tr_{name}");
    if f.len() > 63 {
        return Err("Trigger name too long".into());
    }
    Ok(object(&f))
}

fn parse(sql: &str) -> Result<(Vec<String>, Vec<Layout>)> {
    let mut p = Parser::new(sql)?;
    let result = p.statement()?;
    p.finish()?;
    Ok((result, p.fields))
}

// Keep quotes on identifiers and literals until their grammar position is known.
fn lex(sql: &str) -> Result<Vec<String>> {
    if sql.contains('\0') {
        return Err("NUL in DDL".into());
    }
    let mut chars = sql.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(c) = chars.next() {
        let mut word = c.to_string();
        match c {
            c if c.is_whitespace() => continue,
            '-' if chars.peek() == Some(&'-') => {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                loop {
                    match chars.next() {
                        Some('*') if chars.peek() == Some(&'/') => {
                            chars.next();
                            break;
                        }
                        None => return Err("Unterminated comment".into()),
                        _ => {}
                    }
                }
                continue;
            }
            '\'' | '"' => loop {
                let ch = chars.next().ok_or("Unterminated quote")?;
                word.push(ch);
                if ch == c {
                    if chars.peek() != Some(&c) {
                        break;
                    }
                    word.push(chars.next().unwrap());
                }
            },
            c if c.is_ascii_alphanumeric() || c == '_' => {
                while let Some(&next) = chars.peek() {
                    if !(next.is_ascii_alphanumeric() || matches!(next, '_' | '$')) {
                        break;
                    }
                    word.push(chars.next().unwrap());
                }
                word.make_ascii_lowercase();
            }
            '<' | '>' if chars.peek() == Some(&'=') || (c == '<' && chars.peek() == Some(&'>')) => {
                word.push(chars.next().unwrap())
            }
            '(' | ')' | ',' | ';' | '.' | '+' | '-' | '*' | '/' | '=' | '<' | '>' => (),
            _ => return Err("Unsupported character in DDL".into()),
        }
        tokens.push(word);
    }
    Ok(tokens)
}

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn object(name: &str) -> String {
    format!("public.{}", q(name))
}

fn literal(value: &str) -> String {
    format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

struct Parser {
    tokens: Vec<String>,
    i: usize,
    fields: Vec<Layout>,
    parent: Option<String>,
}

impl Parser {
    fn new(sql: &str) -> Result<Self> {
        Ok(Self {
            tokens: lex(sql)?,
            i: 0,
            fields: vec![],
            parent: None,
        })
    }
    fn finish(&mut self) -> Result<()> {
        self.take(";");
        if self.peek().is_empty() {
            Ok(())
        } else {
            Err(format!("Unsupported DDL suffix at token {}", self.i))
        }
    }
    fn peek(&self) -> &str {
        self.tokens.get(self.i).map(String::as_str).unwrap_or("")
    }
    fn next(&mut self) -> Result<String> {
        let s = self
            .tokens
            .get(self.i)
            .ok_or("Unexpected end of DDL")?
            .clone();
        self.i += 1;
        Ok(s)
    }
    fn take(&mut self, word: &str) -> bool {
        if self.peek() != word {
            return false;
        }
        self.i += 1;
        true
    }
    fn expect(&mut self, word: &str) -> Result<()> {
        if !self.take(word) {
            return Err(format!("Expected {word} at token {}", self.i));
        }
        Ok(())
    }
    fn name(&mut self) -> Result<String> {
        let mut n = self.next()?;
        if n.starts_with('"') {
            n = n[1..n.len() - 1].replace("\"\"", "\"");
            if n == n.to_uppercase() {
                n = n.to_lowercase();
            }
        } else if !n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return Err("Expected identifier".into());
        }
        if n.is_empty() || n.len() > 63 || n.chars().any(char::is_control) {
            return Err("Invalid PostgreSQL identifier".into());
        }
        Ok(n)
    }
    fn id(&mut self) -> Result<String> {
        Ok(q(&self.name()?))
    }
    fn relation(&mut self) -> Result<String> {
        let n = self.name()?;
        if n.starts_with("_firebird_") || n.starts_with("_postfire_") || n.starts_with("rdb$") {
            return Err("Reserved relation".into());
        }
        Ok(n)
    }
    fn number(&mut self) -> Result<usize> {
        self.next()?
            .parse()
            .map_err(|_| "Expected nonnegative integer".into())
    }
    fn signed(&mut self) -> Result<String> {
        let sign = if self.take("-") { "-" } else { "" };
        Ok(format!("{sign}{}", self.number()?))
    }
    fn ids(&mut self) -> Result<String> {
        let mut s = vec![self.id()?];
        while self.take(",") {
            s.push(self.id()?);
        }
        Ok(s.join(", "))
    }
    fn group(&mut self) -> Result<String> {
        self.expect("(")?;
        let ids = self.ids()?;
        self.expect(")")?;
        Ok(format!("({ids})"))
    }
    fn charset(&mut self) -> Result<i32> {
        if !self.take("character") {
            return Ok(0);
        }
        self.expect("set")?;
        match self.next()?.as_str() {
            "none" => Ok(0),
            "octets" => Ok(1),
            "ascii" => Ok(2),
            "utf8" => Ok(4),
            "unicode_fss" => Ok(3),
            _ => Err("Unsupported character set".into()),
        }
    }

    fn datatype(&mut self, table: &str, column: &str) -> Result<String> {
        let token = self.next()?;
        let mut sub = 0;
        let mut scale = 0;
        let mut charset = 0;
        let (kind, len, pg) = match token.as_str() {
            "smallint" => (7, 2, "smallint".into()),
            "integer" | "int" => (8, 4, "integer".into()),
            "bigint" => (16, 8, "bigint".into()),
            "int128" => (26, 16, "numeric(39,0)".into()),
            "numeric" | "decimal" | "dec" => {
                let mut precision = 9;
                if self.take("(") {
                    precision = self.number()?;
                    if self.take(",") {
                        let n = self.number()?;
                        if n > precision || n > 38 {
                            return Err("Invalid scale".into());
                        }
                        scale = -(n as i32);
                    }
                    self.expect(")")?;
                }
                sub = if token == "numeric" { 1 } else { 2 };
                let (kind, len) = match precision {
                    1..=4 if sub == 1 => (7, 2),
                    1..=9 => (8, 4),
                    10..=18 => (16, 8),
                    19..=38 => (26, 16),
                    _ => return Err("Invalid precision".into()),
                };
                (kind, len, format!("numeric({precision},{})", -scale))
            }
            "decfloat" => {
                let precision = if self.take("(") {
                    let n = self.number()?;
                    self.expect(")")?;
                    n
                } else {
                    34
                };
                match precision {
                    16 => (24, 8, "numeric".into()),
                    34 => (25, 16, "numeric".into()),
                    _ => return Err("Invalid decfloat precision".into()),
                }
            }
            "float" | "real" => (10, 4, "real".into()),
            "double" => {
                self.expect("precision")?;
                (27, 8, "double precision".into())
            }
            "date" => (12, 4, "date".into()),
            "time" | "timestamp" => {
                let zone = self.take("with");
                if zone || self.take("without") {
                    self.expect("time")?;
                    self.expect("zone")?;
                }
                match (token.as_str(), zone) {
                    ("time", false) => (13, 4, "time".into()),
                    ("time", true) => (28, 8, "time with time zone".into()),
                    (_, false) => (35, 8, "timestamp".into()),
                    (_, true) => (29, 12, "timestamp with time zone".into()),
                }
            }
            "boolean" => (23, 1, "boolean".into()),
            "char" | "character" | "varchar" | "binary" | "varbinary" => {
                let varying = matches!(token.as_str(), "varchar" | "varbinary")
                    || (token == "character" && self.take("varying"));
                let n = if self.take("(") {
                    let n = self.number()?;
                    self.expect(")")?;
                    n
                } else if varying {
                    return Err("Missing varchar size".into());
                } else {
                    1
                };
                charset = if matches!(token.as_str(), "binary" | "varbinary") {
                    1
                } else {
                    self.charset()?
                };
                let width = match charset {
                    4 => 4,
                    3 => 3,
                    _ => 1,
                };
                if n == 0 || n > 32767 / width {
                    return Err("Invalid string width".into());
                }
                let pg = if charset == 1 {
                    "bytea".into()
                } else if varying {
                    format!("varchar({n})")
                } else {
                    format!("char({n})")
                };
                (if varying { 37 } else { 14 }, n * width, pg)
            }
            "blob" => {
                if self.take("sub_type") {
                    sub = match self.next()?.as_str() {
                        "text" | "1" => 1,
                        "binary" | "0" => 0,
                        _ => return Err("Unsupported blob subtype".into()),
                    };
                }
                if self.take("segment") {
                    self.expect("size")?;
                    self.number()?;
                }
                if sub == 1 {
                    charset = self.charset()?;
                }
                (
                    261,
                    8,
                    if sub == 1 {
                        "text".into()
                    } else {
                        "bytea".into()
                    },
                )
            }
            _ => return Err(format!("Unsupported type {token}")),
        };
        self.fields.push((
            table.into(),
            column.into(),
            Field {
                kind,
                sub,
                scale,
                len,
                charset,
            },
        ));
        Ok(pg)
    }

    fn value(&mut self) -> Result<String> {
        match self.peek() {
            "true" | "false" | "null" | "current_date" | "current_time" | "current_timestamp"
            | "localtime" | "localtimestamp" => self.next(),
            "next" => {
                self.next()?;
                self.expect("value")?;
                self.expect("for")?;
                let seq = object(&self.relation()?);
                Ok(format!("pg_catalog.nextval({}::regclass)", literal(&seq)))
            }
            s if s.starts_with('\'') => {
                let s = self.next()?;
                Ok(literal(&s[1..s.len() - 1].replace("''", "'")))
            }
            _ => {
                let mut n = self.signed()?;
                if self.take(".") {
                    let fraction = self.next()?;
                    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("Expected decimal".into());
                    }
                    n.push('.');
                    n.push_str(&fraction);
                }
                Ok(n)
            }
        }
    }

    fn condition(&mut self) -> Result<String> {
        let mut terms = Vec::new();
        loop {
            let id = self.id()?;
            if self.take("is") {
                let not = if self.take("not") { "not " } else { "" };
                self.expect("null")?;
                terms.push(format!("{id} is {not}null"));
            } else {
                let op = self.next()?;
                if !matches!(op.as_str(), "=" | "<>" | "<" | ">" | "<=" | ">=") {
                    return Err("Invalid comparison".into());
                }
                terms.push(format!("{id} {op} {}", self.value()?));
            }
            if !matches!(self.peek(), "and" | "or") {
                break;
            }
            terms.push(self.next()?);
        }
        Ok(terms.join(" "))
    }
    fn references(&mut self) -> Result<String> {
        self.expect("references")?;
        let mut s = format!("references {}", object(&self.relation()?));
        if self.peek() == "(" {
            s.push_str(&self.group()?);
        }
        while self.take("on") {
            let event = self.next()?;
            if !matches!(event.as_str(), "delete" | "update") {
                return Err("Invalid foreign key event".into());
            }
            let action = if self.take("cascade") {
                "cascade"
            } else if self.take("set") {
                if self.take("null") {
                    "set null"
                } else {
                    self.expect("default")?;
                    "set default"
                }
            } else {
                self.expect("no")?;
                self.expect("action")?;
                "no action"
            };
            s.push_str(&format!(" on {event} {action}"));
        }
        Ok(s)
    }
    fn constraint(&mut self, table_level: bool) -> Result<String> {
        let mut out = if self.take("constraint") {
            format!("constraint {} ", self.id()?)
        } else {
            String::new()
        };
        if self.take("primary") {
            self.expect("key")?;
            out.push_str("primary key");
        } else if self.take("unique") {
            out.push_str("unique");
        } else if self.take("check") {
            self.expect("(")?;
            out.push_str(&format!("check ({})", self.condition()?));
            self.expect(")")?;
            return Ok(out);
        } else if table_level {
            self.expect("foreign")?;
            self.expect("key")?;
            out.push_str(&format!(
                "foreign key {} {}",
                self.group()?,
                self.references()?
            ));
            return Ok(out);
        } else {
            if self.take("not") {
                self.expect("null")?;
                out.push_str("not null");
            } else if self.take("null") {
                out.push_str("null");
            } else {
                out.push_str(&self.references()?);
            }
            return Ok(out);
        }
        if table_level {
            out.push_str(&self.group()?);
        }
        Ok(out)
    }
    fn definition(&mut self, table: &str) -> Result<String> {
        if matches!(
            self.peek(),
            "constraint" | "primary" | "foreign" | "unique" | "check"
        ) {
            return self.constraint(true);
        }
        let col = self.name()?;
        let mut s = format!("{} {}", q(&col), self.datatype(table, &col)?);
        while !matches!(self.peek(), "" | ";" | "," | ")") {
            if self.take("default") {
                s.push_str(&format!(" default {}", self.value()?));
            } else if self.take("generated") {
                if !self.take("always") {
                    self.expect("by")?;
                    self.expect("default")?;
                }
                self.expect("as")?;
                self.expect("identity")?;
                // CDC supplies the identity value produced by Firebird.
                s.push_str(" generated by default as identity");
            } else {
                s.push(' ');
                s.push_str(&self.constraint(false)?);
            }
        }
        Ok(s)
    }
    fn table(&mut self, create: bool) -> Result<Vec<String>> {
        let table = self.relation()?;
        let obj = object(&table);
        if create {
            self.expect("(")?;
            let mut fields = vec![self.definition(&table)?];
            while self.take(",") {
                fields.push(self.definition(&table)?);
            }
            self.expect(")")?;
            return Ok(vec![format!("create table {obj} ({})", fields.join(", "))]);
        }
        let mut out = vec![];
        loop {
            let change = if self.take("add") {
                self.take("column");
                format!("add {}", self.definition(&table)?)
            } else if self.take("drop") {
                let item = if self.take("constraint") {
                    "constraint"
                } else {
                    self.take("column");
                    "column"
                };
                format!("drop {item} {}", self.id()?)
            } else {
                self.expect("alter")?;
                self.take("column");
                let col = self.name()?;
                let id = q(&col);
                if self.take("to") {
                    format!("rename column {id} to {}", self.id()?)
                } else if self.take("type") {
                    format!("alter column {id} type {}", self.datatype(&table, &col)?)
                } else {
                    let action = if self.take("set") {
                        "set"
                    } else {
                        self.expect("drop")?;
                        "drop"
                    };
                    let option = if self.take("default") {
                        if action == "set" {
                            format!("default {}", self.value()?)
                        } else {
                            "default".into()
                        }
                    } else {
                        self.expect("not")?;
                        self.expect("null")?;
                        "not null".into()
                    };
                    format!("alter column {id} {action} {option}")
                }
            };
            out.push(format!("alter table {obj} {change}"));
            if !self.take(",") {
                break;
            }
        }
        Ok(out)
    }
    fn sequence(&mut self, create: bool) -> Result<String> {
        let name = object(&self.relation()?);
        let mut s = format!(
            "{} sequence {name}",
            if create { "create" } else { "alter" }
        );
        if self.take("start") {
            self.expect("with")?;
            s.push_str(&format!(" start with {}", self.signed()?));
        }
        if self.take("restart") {
            self.expect("with")?;
            s.push_str(&format!(" restart with {}", self.signed()?));
        }
        if self.take("increment") {
            self.expect("by")?;
            s.push_str(&format!(" increment by {}", self.signed()?));
        }
        Ok(s)
    }
    fn view(&mut self, replace: bool) -> Result<String> {
        let obj = object(&self.relation()?);
        let names = if self.peek() == "(" {
            self.group()?
        } else {
            String::new()
        };
        self.expect("as")?;
        self.expect("select")?;
        let fields = if self.take("*") {
            "*".into()
        } else {
            self.ids()?
        };
        self.expect("from")?;
        let base = object(&self.relation()?);
        let cond = if self.take("where") {
            format!(" where {}", self.condition()?)
        } else {
            String::new()
        };
        let op = if replace {
            "create or replace"
        } else {
            "create"
        };
        Ok(format!(
            "{op} view {obj}{names} as select {fields} from {base}{cond}"
        ))
    }
    fn trigger_expr(&mut self) -> Result<String> {
        let mut out = Vec::new();
        loop {
            if self.peek() == "new" || self.peek() == "old" {
                let scope = self.next()?;
                self.expect(".")?;
                out.push(format!("{scope}.{}", self.id()?));
            } else {
                out.push(self.value()?);
            }
            if !matches!(self.peek(), "+" | "-" | "*" | "/") {
                break;
            }
            out.push(self.next()?);
        }
        Ok(out.join(" "))
    }
    fn trigger(&mut self, registered: Option<&str>, replace: bool) -> Result<Vec<String>> {
        let name = self.relation()?;
        let function = trigger_function(&name)?;
        let table = if self.take("for") {
            Some(self.relation()?)
        } else {
            None
        };
        let explicitly_enabled = self.take("active") || self.take("inactive");
        if replace && explicitly_enabled && matches!(self.peek(), "" | ";") {
            let t = registered.ok_or("Missing registered trigger parent")?;
            if table.as_deref().is_some_and(|x| x != t) {
                return Err("Trigger parent changed".into());
            }
            return Ok(vec![format!(
                "alter table {} disable trigger {}",
                object(t),
                q(&name)
            )]);
        }
        self.expect("before")?;
        let mut events = vec![];
        loop {
            let event = self.next()?;
            if !matches!(event.as_str(), "insert" | "update") {
                return Err("Unsupported trigger event".into());
            }
            events.push(event);
            if !self.take("or") {
                break;
            }
        }
        let table = if let Some(t) = table {
            t
        } else if self.take("on") {
            self.relation()?
        } else {
            registered.ok_or("Missing trigger parent")?.to_owned()
        };
        if registered.is_some_and(|t| t != table) {
            return Err("Trigger parent changed".into());
        }
        self.parent = Some(table.clone());
        let table = object(&table);
        if self.take("position") {
            self.number()?;
        }
        self.expect("as")?;
        self.expect("begin")?;
        let mut body = String::from("begin ");
        while !self.take("end") {
            self.expect("new")?;
            self.expect(".")?;
            let col = self.id()?;
            self.expect("=")?;
            body.push_str(&format!("new.{col} := {}; ", self.trigger_expr()?));
            self.expect(";")?;
        }
        body.push_str("return new; end;");
        let id = q(&name);
        let create = if replace {
            "create or replace"
        } else {
            "create"
        };
        // Firebird already executed the trigger. Keep the definition for
        // inspection, but do not evaluate assignments twice during replay.
        Ok(vec![
            format!("{create} function {function}() returns trigger language plpgsql set search_path = pg_catalog as {}",literal(&body)),
            format!("{create} trigger {id} before {} on {table} for each row execute function {function}()",events.join(" or ")),
            format!("alter table {table} disable trigger {id}")
        ])
    }
    fn statement(&mut self) -> Result<Vec<String>> {
        if self.take("drop") {
            let kind = match self.next()?.as_str() {
                "table" => "table",
                "view" => "view",
                "index" => "index",
                "generator" | "sequence" => "sequence",
                _ => return Err("Unsupported DROP".into()),
            };
            return Ok(vec![format!("drop {kind} {}", object(&self.relation()?))]);
        }
        let create = self.take("create");
        if !create {
            self.expect("alter")?;
        }
        let replace = create && self.take("or");
        if replace {
            self.expect("alter")?;
        }
        if self.take("view") {
            return Ok(vec![self.view(replace || !create)?]);
        }
        if create && self.take("trigger") {
            return self.trigger(None, false);
        }
        if replace {
            return Err("Unsupported CREATE OR ALTER".into());
        }
        if self.take("table") {
            return self.table(create);
        }
        if self.take("sequence") || self.take("generator") {
            return Ok(vec![self.sequence(create)?]);
        }
        if !create {
            return Err("Unsupported ALTER".into());
        }
        let unique = if self.take("unique") { "unique " } else { "" };
        let desc = self.take("descending") || self.take("desc");
        if !desc && !self.take("ascending") {
            self.take("asc");
        }
        self.expect("index")?;
        let index = self.id()?;
        self.expect("on")?;
        let table = self.relation()?;
        self.parent = Some(table.clone());
        let obj = object(&table);
        self.expect("(")?;
        let mut cols = vec![self.id()?];
        while self.take(",") {
            cols.push(self.id()?);
        }
        self.expect(")")?;
        if desc {
            for col in &mut cols {
                col.push_str(" desc");
            }
        }
        Ok(vec![format!(
            "create {unique}index {index} on {obj} ({})",
            cols.join(", ")
        )])
    }
}
