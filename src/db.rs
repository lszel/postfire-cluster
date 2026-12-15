//! Native client bindings for the 64-bit Linux.
use crate::{Result, Rows};
use std::ffi::{c_void, CStr, CString};
use std::ptr::null_mut;
fn c(s: &str) -> Result<CString> {
    CString::new(s).map_err(|e| e.to_string())
}

type Ptr = *mut c_void;
#[link(name = "pq")]
extern "C" {
    fn PQconnectdb(s: *const i8) -> Ptr;
    fn PQstatus(p: Ptr) -> i32;
    fn PQerrorMessage(p: Ptr) -> *const i8;
    fn PQfinish(p: Ptr);
    fn PQexec(p: Ptr, s: *const i8) -> Ptr;
    fn PQresultStatus(r: Ptr) -> i32;
    fn PQntuples(r: Ptr) -> i32;
    fn PQnfields(r: Ptr) -> i32;
    fn PQgetisnull(r: Ptr, i: i32, j: i32) -> i32;
    fn PQgetvalue(r: Ptr, i: i32, j: i32) -> *const i8;
    fn PQclear(r: Ptr);
}
pub struct Pg(Ptr);
impl Drop for Pg {
    fn drop(&mut self) {
        unsafe { PQfinish(self.0) }
    }
}
impl Pg {
    pub fn open(conninfo: &str) -> Result<Self> {
        let s = c(conninfo)?;
        unsafe {
            let mut p = Self(PQconnectdb(s.as_ptr()));
            if p.0.is_null() {
                return Err("libpq allocation failed".into());
            }
            if PQstatus(p.0) != 0 {
                return Err(p.error());
            }
            p.exec("SET search_path=public,pg_catalog; SET client_encoding='UTF8'; SET TIME ZONE 'UTC'; SET lock_timeout='5s'; SET standard_conforming_strings=on")?;
            Ok(p)
        }
    }
    fn error(&self) -> String {
        unsafe {
            CStr::from_ptr(PQerrorMessage(self.0))
                .to_string_lossy()
                .into_owned()
        }
    }
    pub fn query(&mut self, sql: &str) -> Result<Rows> {
        let sql = c(sql)?;
        unsafe {
            let r = PQexec(self.0, sql.as_ptr());
            if r.is_null() {
                return Err(self.error());
            }
            let result = if matches!(PQresultStatus(r), 1 | 2) {
                Ok((0..PQntuples(r))
                    .map(|i| {
                        (0..PQnfields(r))
                            .map(|j| {
                                if PQgetisnull(r, i, j) != 0 {
                                    None
                                } else {
                                    Some(
                                        CStr::from_ptr(PQgetvalue(r, i, j))
                                            .to_string_lossy()
                                            .into_owned(),
                                    )
                                }
                            })
                            .collect()
                    })
                    .collect())
            } else {
                Err(self.error())
            };
            PQclear(r);
            result
        }
    }
    pub fn exec(&mut self, s: &str) -> Result<()> {
        self.query(s).map(drop)
    }
}

type Status = *mut isize;
type Handle = *mut u32;
#[repr(C)]
struct Var {
    kind: i16,
    scale: i16,
    sub: i16,
    len: i16,
    data: *mut u8,
    ind: *mut i16,
    names: [u8; 136],
}
#[repr(C)]
struct Da {
    version: i16,
    id: [u8; 8],
    bytes: i32,
    capacity: i16,
    count: i16,
    vars: [Var; 256],
}
#[link(name = "fbclient")]
extern "C" {
    fn isc_attach_database(
        s: Status,
        n: i16,
        dsn: *const i8,
        h: Handle,
        l: i16,
        params: *const u8,
    ) -> isize;
    fn isc_detach_database(s: Status, h: Handle) -> isize;
    fn isc_start_transaction(s: Status, t: Handle, n: i16, ...) -> isize;
    fn isc_rollback_transaction(s: Status, t: Handle) -> isize;

    fn isc_dsql_allocate_statement(s: Status, h: Handle, q: Handle) -> isize;
    fn isc_dsql_prepare(
        s: Status,
        t: Handle,
        q: Handle,
        n: u16,
        sql: *const i8,
        d: u16,
        da: *mut Da,
    ) -> isize;
    fn isc_dsql_execute(s: Status, t: Handle, q: Handle, d: u16, da: *mut Da) -> isize;
    fn isc_dsql_fetch(s: Status, q: Handle, d: u16, da: *mut Da) -> isize;
    fn isc_dsql_free_statement(s: Status, q: Handle, mode: u16) -> isize;
    fn isc_open_blob2(
        s: Status,
        h: Handle,
        t: Handle,
        b: Handle,
        id: *const u8,
        l: i16,
        p: *const u8,
    ) -> isize;
    fn isc_get_segment(s: Status, b: Handle, l: *mut u16, n: u16, p: *mut u8) -> isize;
    fn isc_close_blob(s: Status, b: Handle) -> isize;
    fn fb_interpret(buf: *mut i8, n: u32, s: *mut *const isize) -> i32;
}
fn fb_error(status: &[isize; 20]) -> String {
    let mut p = status.as_ptr();
    let mut buf = [0; 1024];
    let mut text = String::new();
    unsafe {
        while fb_interpret(buf.as_mut_ptr(), 1024, &mut p) > 0 {
            text.push_str(&CStr::from_ptr(buf.as_ptr()).to_string_lossy());
            text.push(' ')
        }
    }
    text
}
macro_rules! call {($func:ident,$($arg:expr),*)=>{{
 let mut status=[0;20];
 if $func(status.as_mut_ptr(),$($arg),*)!=0{return Err(fb_error(&status))}
}}}
pub struct Fb {
    db: u32,
    tx: u32,
}
struct Statement(u32);
impl Drop for Statement {
    fn drop(&mut self) {
        unsafe {
            isc_dsql_free_statement([0; 20].as_mut_ptr(), &mut self.0, 2);
        }
    }
}
impl Drop for Fb {
    fn drop(&mut self) {
        unsafe {
            if self.tx != 0 {
                isc_rollback_transaction([0; 20].as_mut_ptr(), &mut self.tx);
            }
            if self.db != 0 {
                isc_detach_database([0; 20].as_mut_ptr(), &mut self.db);
            }
        }
    }
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::from("\\x");
    for b in bytes {
        write!(s, "{b:02x}").unwrap()
    }
    s
}
impl Fb {
    pub fn open(config: &crate::Config, dsn_key: &str) -> Result<Self> {
        let dsn = c(&config.required(dsn_key)?)?;
        let mut dpb = vec![1u8];
        for (key, value) in [
            (28, config.required("POSTFIRE_FB_USER")?),
            (29, config.required("POSTFIRE_FB_PASSWORD")?),
            (48, "UTF8".into()),
        ] {
            dpb.push(key);
            dpb.push(value.len().try_into().map_err(|_| "DPB too long")?);
            dpb.extend(value.as_bytes())
        }
        let mut f = Self { db: 0, tx: 0 };
        unsafe {
            call!(
                isc_attach_database,
                0,
                dsn.as_ptr(),
                &mut f.db,
                dpb.len() as i16,
                dpb.as_ptr()
            );
        }
        crate::install_stop_handler();
        f.begin()?;
        Ok(f)
    }
    fn begin(&mut self) -> Result<()> {
        unsafe {
            call!(
                isc_start_transaction,
                &mut self.tx,
                1,
                &mut self.db as *mut u32,
                0i32,
                std::ptr::null::<u8>()
            );
        }
        Ok(())
    }
    fn blob(&mut self, id: &[u8], text: bool) -> Result<String> {
        let mut b = 0;
        let mut data = vec![];
        let mut block = [0; 16384];
        unsafe {
            call!(
                isc_open_blob2,
                &mut self.db,
                &mut self.tx,
                &mut b,
                id.as_ptr(),
                0,
                std::ptr::null()
            );
            loop {
                let mut n = 0;
                let mut s = [0; 20];
                match isc_get_segment(s.as_mut_ptr(), &mut b, &mut n, 16384, block.as_mut_ptr()) {
                    0 | 335544366 => data.extend_from_slice(&block[..n as usize]),
                    335544367 => break,
                    _ => {
                        isc_close_blob([0; 20].as_mut_ptr(), &mut b);
                        return Err(fb_error(&s));
                    }
                }
            }
            call!(isc_close_blob, &mut b);
        }
        if text {
            String::from_utf8(data).map_err(|e| e.to_string())
        } else {
            Ok(hex(&data))
        }
    }
    pub fn query(&mut self, sql: &str) -> Result<Rows> {
        let sql = c(sql)?;
        // SQLDA pointers refer to fixed-size buffers owned until the last fetch.
        unsafe {
            let mut da: Box<Da> = Box::new(std::mem::zeroed());
            da.version = 1;
            da.capacity = 256;
            let mut q = Statement(0);
            call!(isc_dsql_allocate_statement, &mut self.db, &mut q.0);
            call!(
                isc_dsql_prepare,
                &mut self.tx,
                &mut q.0,
                0,
                sql.as_ptr(),
                3,
                &mut *da
            );
            if da.count < 1 || da.count > da.capacity {
                return Err("Unsupported column count".into());
            }
            let n = da.count as usize;
            let mut buffers = Vec::new();
            let mut inds = vec![0i16; n];
            let mut binary = vec![false; n];
            for (i, v) in da.vars[..n].iter_mut().enumerate() {
                if v.kind & !1 != 520 {
                    binary[i] = matches!(v.kind & !1, 448 | 452) && v.sub == 1;
                    v.kind = 449;
                    v.len = v.len.saturating_mul(4).max(512);
                    v.scale = 0;
                    v.sub = if binary[i] { 1 } else { 4 };
                }
                let mut buf = vec![0u8; v.len as usize + 2];
                v.data = buf.as_mut_ptr();
                v.ind = inds.as_mut_ptr().add(i);
                buffers.push(buf);
            }
            call!(isc_dsql_execute, &mut self.tx, &mut q.0, 3, null_mut());
            let mut rows = vec![];
            loop {
                let mut s = [0; 20];
                match isc_dsql_fetch(s.as_mut_ptr(), &mut q.0, 3, &mut *da) {
                    100 => break,
                    0 => (),
                    _ => return Err(fb_error(&s)),
                }
                let mut row = vec![];
                for i in 0..n {
                    let v = &da.vars[i];
                    let buf = &buffers[i];
                    if inds[i] < 0 {
                        row.push(None);
                        continue;
                    }
                    let value = if v.kind & !1 == 520 {
                        self.blob(buf, v.sub == 1)?
                    } else {
                        let len = u16::from_ne_bytes([buf[0], buf[1]]) as usize;
                        let bytes = buf.get(2..2 + len).ok_or("Invalid SQLDA length")?;
                        if binary[i] {
                            hex(bytes)
                        } else {
                            String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())?
                        }
                    };
                    row.push(Some(value))
                }
                rows.push(row)
            }
            Ok(rows)
        }
    }
}
