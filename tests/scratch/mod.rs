//! Short paths for synthetic live projects and Unix socket tests.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct Project(PathBuf, String);

impl Project {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("kt-{pid}-{nonce:x}-{id}"));
        let stamp = format!("kicad-test-v1\n{pid}\n{nonce}\n{id}\n{name}\n");
        // A collision must leave the other project's files alone.
        fs::create_dir(&path).unwrap();
        let project = Self(path, stamp);
        fs::File::create_new(project.join(".owner"))
            .unwrap()
            .write_all(project.1.as_bytes())
            .unwrap();
        project
    }
}

impl std::ops::Deref for Project {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let marker = self.join(".owner");
        if !self.symlink_metadata().is_ok_and(|m| m.is_dir())
            || !marker.symlink_metadata().is_ok_and(|m| m.is_file())
            || fs::read_to_string(marker).as_ref().ok() != Some(&self.1)
        {
            eprintln!("Keeping unverified test project {}", self.0.display());
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Keeping {}: {error}", self.0.display());
        }
    }
}
