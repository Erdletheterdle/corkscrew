use super::{fs, Path, PathBuf, Res};
use std::fmt::Write;
use std::os::unix::fs::MetadataExt;

pub(super) fn entries(dir: &Path) -> Res<Vec<PathBuf>> {
    let err = |e| format!("reading {}: {e}", dir.display());
    let mut paths: Vec<_> = fs::read_dir(dir)
        .map_err(err)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(err)?;
    paths.sort();
    Ok(paths)
}

// Only stat files at launch. Identity catches a replacement with preserved
// timestamps. Size and mtime catch in-place edits. Hard-linking changes ctime.
pub(super) fn snapshot(engine: &Path) -> Res<String> {
    let mut stamp = format!("v1 {engine:?}\n");
    let lib = engine.join("lib/wine");
    for path in entries(&lib)? {
        writeln!(stamp, "lib {:?}", path.file_name().unwrap()).unwrap();
    }
    let mut files = vec![engine.join("bin/wine"), engine.join("bin/wineserver")];
    files.extend(entries(&lib.join("x86_64-unix"))?);
    for p in files {
        let m = fs::metadata(&p).map_err(|e| format!("reading {}: {e}", p.display()))?;
        writeln!(
            stamp,
            "{p:?} {} {} {} {} {}",
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        )
        .unwrap();
    }
    Ok(stamp)
}
