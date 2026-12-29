use std::fs;
use std::io::{self, Write};
use std::path::Path;

use tempfile::NamedTempFile;
use uuid::Uuid;

pub fn load_or_create_namespace(state_dir: &Path) -> io::Result<Uuid> {
    let path = state_dir.join("printer-namespace");
    match read_namespace(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }

    fs::create_dir_all(state_dir)?;
    let namespace = Uuid::new_v4();
    let mut file = NamedTempFile::new_in(state_dir)?;
    writeln!(file, "{namespace}")?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok(namespace),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => read_namespace(&path),
        Err(error) => Err(error.error),
    }
}

fn read_namespace(path: &Path) -> io::Result<Uuid> {
    fs::read_to_string(path)?
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid printer namespace"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_namespace_across_starts() -> io::Result<()> {
        let state = tempfile::tempdir()?;
        let first = load_or_create_namespace(state.path())?;
        assert_eq!(first, load_or_create_namespace(state.path())?);
        Ok(())
    }

    #[test]
    fn concurrent_starts_use_the_same_namespace() -> io::Result<()> {
        let state = tempfile::tempdir()?;
        std::thread::scope(|scope| {
            let first = scope.spawn(|| load_or_create_namespace(state.path()));
            let second = load_or_create_namespace(state.path())?;
            assert_eq!(first.join().unwrap()?, second);
            Ok(())
        })
    }
}
