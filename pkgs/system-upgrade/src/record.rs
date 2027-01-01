//! Keeps the logs of the last runs, for when the terminal no longer shows them.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use jiff::ZonedDateTime;

const KEPT: usize = 10;

pub struct Record {
    pub path: PathBuf,
    file: File,
    /// Why something is missing from it.
    pub error: Option<io::Error>,
}

impl Record {
    /// Start the log of a new run, and delete the oldest ones.
    pub fn create(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let name = ZonedDateTime::now()
            .strftime("%Y-%m-%d_%H-%M-%S.log")
            .to_string();
        let record = Self::open(directory.join(name))?;
        let mut logs = fs::read_dir(directory)?
            .map(|entry| Ok(entry?.path()))
            .collect::<io::Result<Vec<_>>>()?;
        logs.retain(|path| path.extension().is_some_and(|extension| extension == "log"));
        logs.sort();
        for old in logs.iter().rev().skip(KEPT) {
            fs::remove_file(old)?;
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
    use super::*;

    #[test]
    fn only_the_last_runs_are_kept() {
        let directory =
            std::env::temp_dir().join(format!("system-upgrade-logs-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        for day in 1..=12 {
            File::create(directory.join(format!("2020-01-{day:02}_00-00-00.log"))).unwrap();
        }
        File::create(directory.join("notes.txt")).unwrap();
        let record = Record::create(&directory).unwrap();
        let mut left: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        left.sort();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(left.len(), KEPT + 1);
        assert_eq!(left[0], directory.join("2020-01-04_00-00-00.log"));
        assert!(left.contains(&record.path) && left.contains(&directory.join("notes.txt")));
    }
}
