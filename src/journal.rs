use crate::Result;
use std::{fs, path::Path};
fn io(e: std::io::Error) -> String {
    e.to_string()
}
pub fn archive(path: &Path, seq: u64, dir: &Path) -> Result<()> {
    move_to_archive(path, &dir.join(path.file_name().unwrap()), seq)
}
fn move_to_archive(path: &Path, dest: &Path, seq: u64) -> Result<()> {
    let archive = dest.parent().unwrap();
    if dest.exists() {
        if fs::read(&path).map_err(io)? != fs::read(&dest).map_err(io)? {
            return Err(format!("Conflicting archive: {dest:?}"));
        }
    } else {
        let tmp = dest.with_extension(format!("partial-{seq}"));
        fs::copy(&path, &tmp).map_err(io)?;
        fs::File::open(&tmp).map_err(io)?.sync_all().map_err(io)?;
        fs::rename(tmp, &dest).map_err(io)?;
        fs::File::open(&archive)
            .map_err(io)?
            .sync_all()
            .map_err(io)?;
    }
    fs::remove_file(path).map_err(io)?;
    println!("Archived segment {seq}");
    Ok(())
}
