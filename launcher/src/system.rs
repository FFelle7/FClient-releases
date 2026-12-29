//! Shared file operations and platform services for both launcher builds.
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(any(test, target_os = "macos"))]
mod mac_rules;

#[cfg(any(test, target_os = "macos"))]
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Java {
    pub dir: Option<PathBuf>,
    pub note: Option<String>,
}

#[cfg(unix)]
pub fn behind_link(path: PathBuf) -> PathBuf {
    if path.is_symlink() { std::fs::canonicalize(&path).unwrap_or(path) } else { path }
}

/// Reserve a staging path with an exclusive create. Never overwrite or clean up another setup's files.
pub(crate) fn reserve_stage<T>(base: PathBuf, create: impl Fn(&Path) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    for n in 1..=100 {
        let mut path = base.clone();
        if n > 1 { path.as_mut_os_string().push(format!(".{n}")); }
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no unused staging name available"))
}

/// Flush before swapping the file. A shared staging name may still be in use
/// by a second launcher, or may refer to a file the player needs.
pub(crate) fn replace_with(path: &Path, write: impl FnOnce(&mut std::fs::File) -> io::Result<()>) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let (tmp, mut file) = reserve_stage(PathBuf::from(tmp), |candidate| {
        if candidate.is_dir() { return Err(io::Error::other("a folder is blocking the temporary file")); }
        std::fs::File::create_new(candidate)
    })?;
    let result = (|| {
        #[cfg(unix)]
        if let Ok(old) = std::fs::metadata(path) { file.set_permissions(old.permissions())?; }
        write(&mut file)
    })().and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn replace_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    replace_with(path, |file| file.write_all(contents))
}

/// Reads another program's SQLite file with the copy of SQLite that comes with Windows.
#[cfg(any(windows, test))]
pub mod sqlite {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    #[cfg_attr(windows, link(name = "winsqlite3", kind = "raw-dylib"))]
    #[cfg_attr(target_os = "macos", link(name = "sqlite3"))]
    unsafe extern "system" {
        fn sqlite3_open_v2(file: *const c_char, db: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
        fn sqlite3_close_v2(db: *mut c_void) -> c_int;
        fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
        fn sqlite3_prepare_v2(db: *mut c_void, sql: *const c_char, len: c_int, statement: *mut *mut c_void, tail: *mut *const c_char) -> c_int;
        fn sqlite3_step(statement: *mut c_void) -> c_int;
        fn sqlite3_column_count(statement: *mut c_void) -> c_int;
        fn sqlite3_column_text(statement: *mut c_void, column: c_int) -> *const c_char;
        fn sqlite3_finalize(statement: *mut c_void) -> c_int;
    }

    const READ_ONLY: c_int = 1;
    const ROW: c_int = 100;
    const DONE: c_int = 101;
    const MAX_ROWS: usize = 1000;

    struct Db(*mut c_void);
    impl Drop for Db {
        fn drop(&mut self) {
            // SAFETY: the handle came from sqlite3_open_v2 and is closed once. SQLite accepts null.
            unsafe { sqlite3_close_v2(self.0) };
        }
    }
    struct Statement(*mut c_void);
    impl Drop for Statement {
        fn drop(&mut self) {
            // SAFETY: the statement came from sqlite3_prepare_v2 and is finalized once, before its database closes.
            unsafe { sqlite3_finalize(self.0) };
        }
    }

    fn open(file: &Path, flags: c_int) -> Result<Db, ()> {
        let file = CString::new(file.to_str().ok_or(())?).map_err(|_| ())?;
        let mut db = Db(null_mut());
        // SAFETY: `file` is NUL-terminated UTF-8. The handle is closed by Db even when opening fails.
        let result = unsafe { sqlite3_open_v2(file.as_ptr(), &mut db.0, flags, null()) };
        if result != 0 { return Err(()); }
        // SAFETY: the database is open.
        unsafe { sqlite3_busy_timeout(db.0, 500) };
        Ok(db)
    }

    /// Every row of one query as text. Any problem, such as a table that no longer exists, is an error.
    pub fn rows(file: &Path, sql: &str) -> Result<Vec<Vec<Option<String>>>, ()> {
        let db = open(file, READ_ONLY)?;
        let sql = CString::new(sql).map_err(|_| ())?;
        let mut statement = Statement(null_mut());
        // SAFETY: the database is open and `sql` is NUL-terminated.
        if unsafe { sqlite3_prepare_v2(db.0, sql.as_ptr(), -1, &mut statement.0, null_mut()) } != 0 { return Err(()); }
        let mut rows = Vec::new();
        loop {
            // SAFETY: the statement was prepared above. Column text is copied before the next step invalidates it.
            unsafe {
                match sqlite3_step(statement.0) {
                    ROW if rows.len() < MAX_ROWS => rows.push((0..sqlite3_column_count(statement.0)).map(|i| {
                        let text = sqlite3_column_text(statement.0, i);
                        (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
                    }).collect()),
                    DONE => return Ok(rows),
                    _ => return Err(()),
                }
            }
        }
    }

    /// Creates a database for a test.
    #[cfg(test)]
    pub fn run(file: &Path, sql: &str) -> Result<(), ()> {
        let db = open(file, 2 | 4)?; // Read, write and create.
        for part in sql.split(';').filter(|p| !p.trim().is_empty()) {
            let part = CString::new(part).unwrap();
            let mut statement = Statement(null_mut());
            // SAFETY: as in `rows`.
            unsafe {
                if sqlite3_prepare_v2(db.0, part.as_ptr(), -1, &mut statement.0, null_mut()) != 0 || sqlite3_step(statement.0) != DONE { return Err(()); }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_preserves_existing_staging_files_and_linked_data() {
        let dir = crate::testutil::temp_dir("staging-preserve");
        let file = dir.join("profiles.json");
        let saved = dir.join("backup.json");
        std::fs::write(&saved, b"saved profiles").unwrap();
        std::fs::hard_link(&saved, dir.join("profiles.json.tmp")).unwrap();
        replace_file(&file, b"new profiles").unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"saved profiles");
        assert_eq!(std::fs::read(dir.join("profiles.json.tmp")).unwrap(), b"saved profiles");
        assert_eq!(std::fs::read(&file).unwrap(), b"new profiles");
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 3);
    }

    #[test]
    fn replace_file_leaves_no_temporary_file() {
        let dir = crate::testutil::temp_dir("replace");
        let file = dir.join("a.json");
        replace_file(&file, b"one").unwrap();
        replace_file(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        // A folder in the way fails without leaving the staged copy behind.
        std::fs::create_dir(dir.join("b.json")).unwrap();
        assert!(replace_file(&dir.join("b.json"), b"x").is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_file_keeps_it_private_and_keeps_links() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testutil::temp_dir("replace-unix");
        let real = dir.join("real.json");
        std::fs::write(&real, b"one").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        replace_file(&behind_link(link.clone()), b"two").unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"two");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
