//! Private, durable storage for one apply journal, bound to a host path.

use crate::domain::{DomainError, DomainResult, ResumeJournal};
use crate::ports::ResumeJournalPort;
use std::fs;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct FsResumeJournal<'a>(pub &'a Path);

impl ResumeJournalPort for FsResumeJournal<'_> {
    fn load(&self) -> DomainResult<Option<ResumeJournal>> {
        let bytes = match fs::read(self.0) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(DomainError::Io(format!(
                    "Cannot read resume journal {}: {err}",
                    self.0.display()
                )));
            }
        };
        serde_json::from_slice::<ResumeJournal>(&bytes)
            .map(Some)
            .map_err(|err| DomainError::InvalidInput(format!("Corrupt resume journal: {err}")))
    }

    fn save(&self, journal: &ResumeJournal) -> DomainResult<()> {
        let bytes = serde_json::to_vec_pretty(journal)?;
        crate::fsutil::atomic_write_journal(self.0, &bytes).map_err(|err| {
            DomainError::Io(format!(
                "Cannot save resume journal {}: {err:#}",
                self.0.display()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::PLAN_VERSION;
    use tempfile::tempdir;

    #[test]
    fn load_distinguishes_missing_corrupt_and_unreadable_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("resume.json");
        let store = FsResumeJournal(&path);
        assert!(store.load().unwrap().is_none());
        fs::write(&path, b"{").unwrap();
        assert!(matches!(store.load(), Err(DomainError::InvalidInput(_))));
        assert!(matches!(
            FsResumeJournal(dir.path()).load(),
            Err(DomainError::Io(_))
        ));
    }

    #[test]
    fn checkpoint_replaces_the_journal_without_changing_shared_directory_permissions() {
        let dir = tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
        }
        let path = dir.path().join("resume.json");
        let store = FsResumeJournal(&path);
        let mut journal = ResumeJournal {
            version: PLAN_VERSION,
            plan_checksum: "0123456789abcdef".into(),
            completed: Default::default(),
            pending_create: None,
            refs: Default::default(),
            results: Vec::new(),
        };
        store.save(&journal).unwrap();
        journal.pending_create = Some((0, "DEMO-1".into()));
        store.save(&journal).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            serde_json::to_vec_pretty(&journal).unwrap()
        );
        assert_eq!(store.load().unwrap(), Some(journal));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
    }
}
