mod changes;
mod db;
mod ddl;
mod engine;
mod journal;
mod record;
mod sync;
mod wire;
use db::{Fb, Pg};
use std::collections::HashMap;
type Result<T> = std::result::Result<T, String>;
type Rows = Vec<Vec<Option<String>>>;
struct Config(HashMap<String, String>);
impl Config {
    fn required(&self, key: &str) -> Result<String> {
        self.0
            .get(key)
            .filter(|v| !v.is_empty())
            .cloned()
            .ok_or_else(|| format!("Missing {key} in config"))
    }
    fn load(path: &str) -> Result<Self> {
        let mut config = HashMap::new();
        for (i, line) in std::fs::read_to_string(path)
            .map_err(|e| e.to_string())?
            .lines()
            .enumerate()
        {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let error = || format!("Invalid or duplicate config key on line {}", i + 1);
            let (k, v) = line.split_once('=').ok_or_else(error)?;
            let k = k.trim();
            if !matches!(
                k,
                "POSTFIRE_FB_DSN"
                    | "POSTFIRE_REPLICA_DSN"
                    | "POSTFIRE_FB_USER"
                    | "POSTFIRE_FB_PASSWORD"
                    | "POSTFIRE_PG"
                    | "POSTFIRE_INBOX"
                    | "POSTFIRE_ARCHIVE"
                    | "FIRST_SEGMENT"
            ) || config.insert(k.to_owned(), v.trim().to_owned()).is_some()
            {
                return Err(error());
            }
        }
        Ok(Self(config))
    }
}
fn main() -> Result<()> {
    let a: Vec<_> = std::env::args().collect();
    let usage = "postfire CONFIG check-replica|init|verify|once|follow";
    if a.len() != 3 {
        return Err(usage.into());
    }
    let config = Config::load(&a[1])?;
    match a[2].as_str() {
        "check-replica" => sync::compare_firebirds(&config),
        "init" => sync::init(
            &config,
            config
                .required("FIRST_SEGMENT")?
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0 && *n < i64::MAX as u64)
                .ok_or("Invalid FIRST_SEGMENT")?,
        ),
        "verify" => sync::verify(&config),
        "once" | "follow" => engine::run(&a[1], config, a[2] == "follow"),
        _ => Err(usage.into()),
    }
}
use std::sync::atomic::{AtomicBool, Ordering};
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}
fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}
// libfbclient installs its own signal handlers on first attachment.
fn install_stop_handler() {
    extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    unsafe {
        signal(15, stop);
        signal(2, stop);
    }
}
