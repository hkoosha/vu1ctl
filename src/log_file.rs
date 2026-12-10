//! The `--log-file` a command writes its diagnostics to, and printing it for
//! `vu1ctl service logs`: the last lines, then what it gets next.
use std::fs::{
    self,
    File,
};
use std::io::{
    self,
    Read,
    Seek,
    SeekFrom,
    Write,
};
use std::path::{
    Path,
    PathBuf,
};
use std::thread;
use std::time::Duration;

use crate::control::error::CommandError;

/// A log larger than this is renamed to `PATH.1` when it is opened.
const ROTATE_BYTES: u64 = 10 * 1024 * 1024;
/// How far back one read goes when looking for the last lines.
const CHUNK: u64 = 64 * 1024;
/// How often following checks the log for more.
const POLL: Duration = Duration::from_millis(250);

/// `PATH.1`, where `open` moves a full log.
fn rotated(path: &Path) -> PathBuf {
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(".1");
    rotated.into()
}

/// Opens the log `path` for appending, first renaming one over 10 MiB to
/// `PATH.1`.
pub fn open(path: &Path) -> io::Result<File> {
    if fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        fs::rename(path, rotated(path))?;
    }
    fs::OpenOptions::new().create(true).append(true).open(path)
}

/// Writes the log `path` to stdout: its last `lines` lines (every line with
/// `None`), reaching back into `PATH.1` when `path` holds fewer, then with
/// `follow` what it gets next until interrupted, also once a new file
/// replaces it. A closed stdout ends it quietly.
pub fn print(
    path: &Path,
    lines: Option<usize>,
    follow: bool,
) -> Result<(), CommandError> {
    let mut out = io::stdout().lock();
    let printed = dump(path, lines, &mut out).and_then(|file| {
        if follow {
            return follow_from(path, file, &mut out);
        }
        out.flush()?;
        if file.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no log yet: the service has not written it",
            ));
        }
        Ok(())
    });
    match printed {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        printed => printed.map_err(|e| {
            CommandError::new("storage", format!("{}: {e}", path.display()))
        }),
    }
}

/// `path` opened for reading, or `None` when there is no such file.
fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Where the last `lines` lines of the first `length` bytes of `file`
/// start, and how many lines there are from there: fewer than `lines` when
/// the file starts sooner.
fn tail_start(
    file: &mut File,
    length: u64,
    lines: usize,
) -> io::Result<(u64, usize)> {
    if lines == 0 || length == 0 {
        return Ok((length, 0));
    }
    // The last byte is left out: a newline there ends the last line rather
    // than starting another.
    let mut end = length - 1;
    let mut buffer = vec![0; usize::try_from(CHUNK.min(end)).unwrap_or(0)];
    let mut found = 0;
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        let chunk = &mut buffer[..usize::try_from(end - start).unwrap_or(0)];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        for (index, _) in chunk
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, byte)| **byte == b'\n')
        {
            found += 1;
            if found == lines {
                return Ok((start + index as u64 + 1, found));
            }
        }
        end = start;
    }
    Ok((0, found + 1))
}

/// The byte range of `file` holding its last `lines` lines (all with
/// `None`); counts them off `lines`.
fn section(
    file: &mut File,
    lines: &mut Option<usize>,
) -> io::Result<(u64, u64)> {
    let length = file.metadata()?.len();
    let Some(wanted) = lines
    else {
        return Ok((0, length));
    };
    let (start, found) = tail_start(file, length, *wanted)?;
    *wanted -= found;
    Ok((start, length))
}

fn copy(
    file: &mut File,
    (start, end): (u64, u64),
    out: &mut impl Write,
) -> io::Result<()> {
    file.seek(SeekFrom::Start(start))?;
    io::copy(&mut file.take(end - start), out).map(drop)
}

/// Writes the last `lines` lines (all with `None`) of the log `path` and,
/// as far as it holds fewer, of `PATH.1` before them; returns `path` open
/// at the end of what it wrote, `None` when there is no such file.
fn dump(
    path: &Path,
    lines: Option<usize>,
    out: &mut impl Write,
) -> io::Result<Option<File>> {
    let mut remaining = lines;
    let mut current = open_existing(path)?;
    let newest = current
        .as_mut()
        .map(|file| section(file, &mut remaining))
        .transpose()?;
    if remaining != Some(0)
        && let Some(mut older) = open_existing(&rotated(path))?
    {
        let range = section(&mut older, &mut remaining)?;
        copy(&mut older, range, out)?;
    }
    if let (Some(file), Some(range)) = (current.as_mut(), newest) {
        copy(file, range, out)?;
    }
    Ok(current)
}

/// Writes what the log `path` gets after `file`'s position, polling until
/// writing fails. A file shorter than what was read has replaced it (`open`
/// renamed the full one away): that one is read from its start.
fn follow_from(
    path: &Path,
    mut file: Option<File>,
    out: &mut impl Write,
) -> io::Result<()> {
    loop {
        let read = match file.as_mut() {
            Some(file) => {
                io::copy(file, out)?;
                out.flush()?;
                Some(file.stream_position()?)
            }
            None => None,
        };
        let replaced = match (read, fs::metadata(path)) {
            (_, Err(_)) => false,
            (None, Ok(_)) => true,
            (Some(read), Ok(metadata)) => metadata.len() < read,
        };
        if replaced {
            file = open_existing(path)?;
        }
        else {
            thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{
        dump,
        rotated,
    };

    fn log_dir(name: &str) -> PathBuf {
        let directory = std::env::temp_dir()
            .join(format!("vu1-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn dumped(
        path: &std::path::Path,
        lines: Option<usize>,
    ) -> String {
        let mut out = Vec::new();
        dump(path, lines, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_last_lines_reach_back_into_the_rotated_log() {
        let directory = log_dir("rotated");
        let path = directory.join("vu1.log");
        fs::write(rotated(&path), "a\nb\nc\n").unwrap();
        fs::write(&path, "d\ne\n").unwrap();
        assert_eq!(dumped(&path, Some(1)), "e\n");
        assert_eq!(dumped(&path, Some(2)), "d\ne\n");
        assert_eq!(dumped(&path, Some(4)), "b\nc\nd\ne\n");
        assert_eq!(dumped(&path, Some(9)), "a\nb\nc\nd\ne\n");
        assert_eq!(dumped(&path, None), "a\nb\nc\nd\ne\n");
        assert_eq!(dumped(&path, Some(0)), "");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn an_unfinished_last_line_and_empty_lines_count_as_lines() {
        let directory = log_dir("partial");
        let path = directory.join("vu1.log");
        fs::write(&path, "a\n\nb").unwrap();
        assert_eq!(dumped(&path, Some(1)), "b");
        assert_eq!(dumped(&path, Some(2)), "\nb");
        assert_eq!(dumped(&path, Some(3)), "a\n\nb");
        fs::write(&path, "\n").unwrap();
        assert_eq!(dumped(&path, Some(1)), "\n");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn lines_are_found_across_read_chunks() {
        let directory = log_dir("chunks");
        let path = directory.join("vu1.log");
        let line = format!("{}\n", "x".repeat(1000));
        fs::write(&path, line.repeat(200)).unwrap();
        assert_eq!(dumped(&path, Some(150)), line.repeat(150));
        fs::remove_dir_all(&directory).unwrap();
    }
}
