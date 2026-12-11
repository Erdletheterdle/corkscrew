use super::{file_name, fs, Path, Res};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;

fn owned(path: &Path) -> bool {
    !path.is_symlink()
        && fs::read_to_string(path.join("Contents/Info.plist"))
            .is_ok_and(|p| p.contains("<string>local.corkscrew."))
}

fn present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// Exchange directory names in one syscall. Even a killed updater leaves a
// complete bundle at the path Launch Services and the Dock already know.
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn renamex_np(from: *const i8, to: *const i8, flags: u32) -> i32;
    }
    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn renameat2(
            fromfd: i32,
            from: *const std::ffi::c_char,
            tofd: i32,
            to: *const std::ffi::c_char,
            flags: u32,
        ) -> i32;
    }
    // Both names are live NUL-terminated strings. RENAME_SWAP on Darwin and
    // RENAME_EXCHANGE on Linux have value 2. AT_FDCWD is -100 on Linux.
    #[cfg(target_os = "macos")]
    let rc = unsafe { renamex_np(a.as_ptr(), b.as_ptr(), 2) };
    #[cfg(target_os = "linux")]
    let rc = unsafe { renameat2(-100, a.as_ptr(), -100, b.as_ptr(), 2) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(super) fn build_app(app: &Path, build: impl FnOnce(&Path) -> Res<()>) -> Res<()> {
    update_app(app, || Ok(true), build)
}

pub(super) fn update_app(
    app: &Path,
    needed: impl FnOnce() -> Res<bool>,
    build: impl FnOnce(&Path) -> Res<()>,
) -> Res<()> {
    let parent = app.parent().ok_or("missing Applications directory")?;
    let err = |e: io::Error| format!("updating {}: {e}", app.display());
    fs::create_dir_all(parent).map_err(err)?;
    // The kernel releases the lock if this process dies. A sibling rebuild
    // cannot remove our stage or inspect an unfinished recovery.
    let lock = fs::File::open(parent).map_err(err)?;
    lock.lock().map_err(err)?;
    let name = file_name(app);
    let old = parent.join(format!(".{name}.old"));
    let stage = parent.join(format!(".{name}.new"));
    for p in [app, &old] {
        if present(p).map_err(err)? && !owned(p) {
            return Err(format!(
                "corkscrew didn't make {}; move it away first",
                p.display()
            ));
        }
    }
    if old.exists() {
        if app.exists() {
            fs::remove_dir_all(&old).map_err(err)?;
        } else {
            fs::rename(&old, app).map_err(err)?;
        }
    }
    if present(&stage).map_err(err)? {
        // Earlier versions sometimes left an empty write probe here.
        let empty =
            !stage.is_symlink() && fs::read_dir(&stage).is_ok_and(|mut d| d.next().is_none());
        if !(empty
            || owned(&stage)
            || (!stage.is_symlink() && stage.join(".corkscrew-staging").is_file()))
        {
            return Err(format!(
                "unrecognized staging directory {}; move it away first",
                stage.display()
            ));
        }
        fs::remove_dir_all(&stage).map_err(err)?;
    }
    if !needed()? {
        return Ok(());
    }
    fs::create_dir(&stage).map_err(err)?;
    let install = || {
        let marker = stage.join(".corkscrew-staging");
        fs::write(&marker, []).map_err(err)?;
        fs::create_dir(stage.join("Contents")).map_err(err)?;
        build(&stage)?;
        if !owned(&stage) {
            return Err("staged bundle has no Corkscrew identifier".into());
        }
        fs::remove_file(marker).map_err(err)?;
        if app.exists() {
            exchange(&stage, app)
        } else {
            fs::rename(&stage, app)
        }
        .map_err(err)
    };
    let result = install();
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(err)?;
    }
    result
}
