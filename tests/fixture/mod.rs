//! Synthetic file fixtures only. Never adopt a directory left by an older test.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub struct Fixture {
    path: PathBuf,
    // Prevent a second runner from reaping this job if the first runner is killed.
    lease: Option<File>,
}

impl Fixture {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let managed = std::env::var_os("PCB_TEST_TMPDIR").map(PathBuf::from);
        let lease = managed.as_ref().map(|root| {
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
            assert_eq!(root.parent(), Some(workspace));
            assert_eq!(
                root.canonicalize().unwrap(),
                workspace
                    .canonicalize()
                    .unwrap()
                    .join(root.file_name().unwrap())
            );
            let token = root
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix(".pcb-test-")
                .unwrap();
            assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()));
            for entry in [".owner", ".lease"] {
                assert!(root.join(entry).symlink_metadata().unwrap().is_file());
            }
            let file = File::open(root.join(".lease")).unwrap();
            file.try_lock_shared().unwrap();
            let stamp = fs::read_to_string(root.join(".owner")).unwrap();
            assert_eq!(stamp.lines().next(), Some("pcb-test-v1"));
            assert_eq!(stamp.lines().nth(3), root.to_str());
            file
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = if let Some(root) = managed {
            root.join(format!("job-{pid}-{id}"))
        } else {
            // An older standalone runner has no fixture manager.
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            std::env::temp_dir().join(format!("pcb-test-{pid}-{id}-{nonce}"))
        };
        fs::create_dir(&path).unwrap();
        Self { path, lease }
    }
}

impl std::ops::Deref for Fixture {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Fixture {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.lease.is_none() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
