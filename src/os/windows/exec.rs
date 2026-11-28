//! Program lookup through `PATH` and `PATHEXT`, as `cmd.exe` resolves
//! `nvidia-smi` to `nvidia-smi.exe`.
use std::ffi::OsString;
use std::path::{
    Path,
    PathBuf,
};
use std::{
    env,
    fs,
};

/// `PATHEXT` when unset or empty.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// `name` as an existing regular file: as given when it has a path
/// separator, else in each `PATH` directory in order. In each place `name`
/// itself comes first when its extension is in `PATHEXT`, then `name` with
/// each `PATHEXT` extension appended.
pub(super) fn find_executable(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let extensions = extensions();
    if name.contains([
        '/',
        '\\',
        ':',
    ]) {
        return candidate(Path::new(name), &extensions);
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| candidate(&dir.join(name), &extensions))
}

/// `PATHEXT`'s extensions, each with its leading `.`.
fn extensions() -> Vec<String> {
    let parse = |text: &str| -> Vec<String> {
        text.split(';')
            .map(str::trim)
            .filter(|ext| ext.len() > 1 && ext.starts_with('.'))
            .map(str::to_owned)
            .collect()
    };
    let configured = env::var("PATHEXT")
        .map(|text| parse(&text))
        .unwrap_or_default();
    if configured.is_empty() {
        parse(DEFAULT_PATHEXT)
    }
    else {
        configured
    }
}

fn candidate(
    path: &Path,
    extensions: &[String],
) -> Option<PathBuf> {
    let has_known_extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            extensions
                .iter()
                .any(|known| known[1..].eq_ignore_ascii_case(ext))
        });
    if has_known_extension && is_file(path) {
        return Some(path.to_path_buf());
    }
    extensions.iter().find_map(|ext| {
        let mut with_ext = OsString::from(path.as_os_str());
        with_ext.push(ext);
        let with_ext = PathBuf::from(with_ext);
        is_file(&with_ext).then_some(with_ext)
    })
}

fn is_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}
