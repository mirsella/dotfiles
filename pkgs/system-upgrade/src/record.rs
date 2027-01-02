//! Keeps the logs of recent runs, for when the terminal no longer shows them and
//! for agents asked to fix what an upgrade reported (docs/system-upgrade.md).

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use jiff::ZonedDateTime;

const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Record {
    pub path: PathBuf,
    file: File,
    /// Why something is missing from it.
    pub error: Option<io::Error>,
}

impl Record {
    /// Start the log of a new run, and delete those older than `KEPT`.
    pub fn create(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let name = ZonedDateTime::now()
            .strftime("%Y-%m-%d_%H-%M-%S.log")
            .to_string();
        let record = Self::open(directory.join(name))?;
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
            if path.extension().is_some_and(|extension| extension == "log") && age > KEPT {
                fs::remove_file(path)?;
            }
        }
        Ok(record)
    }

    pub fn open(path: PathBuf) -> io::Result<Self> {
        Ok(Self {
            file: OpenOptions::new().append(true).create(true).open(&path)?,
            path,
            error: None,
        })
    }

    /// An upgrade goes on without its log, so the first error is kept for the end.
    pub fn add(&mut self, text: &str) {
        if let Err(error) = writeln!(self.file, "{text}\n") {
            self.error.get_or_insert(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn only_old_logs_are_deleted() {
        let directory =
            std::env::temp_dir().join(format!("system-upgrade-logs-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        for (name, age) in [("old.log", 31), ("recent.log", 29), ("old.txt", 31)] {
            let file = File::create(directory.join(name)).unwrap();
            file.set_modified(SystemTime::now() - day * age).unwrap();
        }
        let record = Record::create(&directory).unwrap();
        let mut left: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        left.sort();
        fs::remove_dir_all(&directory).unwrap();
        let kept = [
            record.path,
            directory.join("old.txt"),
            directory.join("recent.log"),
        ];
        assert_eq!(left, kept);
    }
}
