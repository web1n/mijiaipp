use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct JobIds {
    path: PathBuf,
    next: i32,
    remaining: i32,
}

impl JobIds {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.into(),
            next: 0,
            remaining: 0,
        }
    }

    pub fn allocate(&mut self) -> io::Result<i32> {
        if self.remaining == 0 {
            self.reserve()?;
        }
        let id = self.next;
        self.remaining -= 1;
        self.next = self.next.saturating_add(1);
        Ok(id)
    }

    fn reserve(&mut self) -> io::Result<()> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.join("job-ids.lock"))?;
        lock.lock()?;
        let path = self.path.join("job-ids");
        let last = match fs::read_to_string(&path) {
            Ok(value) => value
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|last| *last >= 0)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "Invalid job ID counter")
                })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error),
        };
        let count = (i32::MAX - last).min(1024);
        if count == 0 {
            return Err(io::Error::other("Job ID space exhausted"));
        }
        let mut temporary = tempfile::NamedTempFile::new_in(&self.path)?;
        writeln!(temporary, "{}", last + count)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        self.next = last + 1;
        self.remaining = count;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_distinct_job_ids_across_concurrent_instances_and_restarts() {
        let state = tempfile::tempdir().unwrap();
        let mut first = JobIds::new(state.path());
        let mut second = JobIds::new(state.path());
        assert_eq!(first.allocate().unwrap(), 1);
        assert_eq!(second.allocate().unwrap(), 1025);
        assert_eq!(first.allocate().unwrap(), 2);
        drop(first);
        drop(second);
        assert_eq!(JobIds::new(state.path()).allocate().unwrap(), 2049);
    }
}
