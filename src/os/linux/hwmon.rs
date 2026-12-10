//! Direct hwmon sysfs source with libsensors-compatible chip names (lib/sysfs.c, lib/data.c).
use std::collections::{
    BTreeMap,
    BTreeSet,
    HashMap,
    HashSet,
};
use std::fs::{
    self,
    File,
};
use std::io::{
    self,
    Read,
};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{
    Path,
    PathBuf,
};

use crate::control::error::CommandError;
use crate::os::SensorBackend;
use crate::sensors::binding::SensorValue;
use crate::sensors::reading::{
    self,
    ChipName,
    Kind,
    Reading,
    SensorId,
    Subfeature,
    SubfeatureName,
    describe,
};

/// `ATTR_MAX` in libsensors: attribute values are short.
const ATTR_MAX: u64 = 128;
const LABEL_MAX: u64 = 4096;
// sensors_feature_type values whose sysfs numbering starts at 1.
const FAN: u16 = 0x01;
const TEMP: u16 = 0x02;
const POWER: u16 = 0x03;
const ENERGY: u16 = 0x04;
const CURR: u16 = 0x05;
const HUMIDITY: u16 = 0x06;
/// Bound on the `device` link chain walked by `find_bus_type`, against link cycles.
const MAX_CHAIN: usize = 64;

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

#[derive(Debug)]
pub(super) struct Hwmon {
    root: PathBuf,
    cache: Option<HashMap<SensorId, Cached>>,
}

#[derive(Debug)]
enum Cached {
    File { path: PathBuf, scale: f64 },
    Ambiguous,
}

struct Chip {
    name: ChipName,
    dir: PathBuf,
    subfeatures: Vec<Entry>,
}
struct Entry {
    name: SubfeatureName,
    subfeature: Subfeature,
}

impl Hwmon {
    pub(super) fn new(sysfs_root: PathBuf) -> Self {
        Self {
            root: sysfs_root,
            cache: None,
        }
    }
}
impl SensorBackend for Hwmon {
    /// Every readable subfeature of every chip with its current value.
    fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        let chips = self.discover()?;
        if chips.is_empty() {
            return Err(source_error(format!(
                "no hwmon sensors found under {}",
                self.root.join("class/hwmon").display()
            )));
        }
        let mut readings = Vec::new();
        for chip in &chips {
            let mut labels = HashMap::new();
            for entry in &chip.subfeatures {
                let label = labels
                    .entry(entry.subfeature.feature.as_str())
                    .or_insert_with(|| {
                        read_label(&chip.dir, &entry.subfeature.feature)
                    })
                    .clone();
                let value = read_value(
                    &chip.dir.join(entry.name.as_str()),
                    entry.subfeature.scale,
                )
                .unwrap_or(None);
                let id =
                    SensorId::from_parts(chip.name.clone(), entry.name.clone());
                readings.push(Reading::new(
                    id,
                    label,
                    value,
                    &entry.subfeature,
                ));
            }
        }
        self.cache = Some(index(&chips));
        Ok(readings)
    }

    /// Read only the requested ids' files. Re-enumerates at most once per call, when an id is
    /// unknown or its file vanished (hwmon renumbering after a driver reload).
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        let mut rebuilt = false;
        if self.cache.is_none() {
            self.cache = Some(index(&self.discover()?));
            rebuilt = true;
        }
        let mut values = BTreeMap::new();
        let mut retry = Vec::new();
        for id in ids {
            match self.lookup(id) {
                Lookup::Value(value) => {
                    values.insert(id.clone(), value);
                }
                Lookup::Missing | Lookup::Vanished if !rebuilt => {
                    retry.push(id)
                }
                Lookup::Missing => {}
                Lookup::Vanished => {
                    values.insert(id.clone(), None);
                }
            }
        }
        if !retry.is_empty() {
            self.cache = Some(index(&self.discover()?));
            for id in retry {
                match self.lookup(id) {
                    Lookup::Value(value) => {
                        values.insert(id.clone(), value);
                    }
                    Lookup::Vanished => {
                        values.insert(id.clone(), None);
                    }
                    Lookup::Missing => {}
                }
            }
        }
        Ok(values)
    }
}

impl Hwmon {
    fn lookup(
        &self,
        id: &SensorId,
    ) -> Lookup {
        match self.cache.as_ref().and_then(|cache| cache.get(id)) {
            None => Lookup::Missing,
            Some(Cached::Ambiguous) => Lookup::Value(None),
            Some(Cached::File { path, scale }) => {
                match read_value(path, *scale) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        Lookup::Vanished
                    }
                    result => Lookup::Value(result.unwrap_or(None)),
                }
            }
        }
    }

    /// `sensors_read_sysfs_chips`: every hwmon class device, chips sorted by name.
    fn discover(&self) -> Result<Vec<Chip>, CommandError> {
        let class = self.root.join("class/hwmon");
        let entries = fs::read_dir(&class)
            .map_err(|e| source_error(format!("{}: {e}", class.display())))?;
        let mut chips = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| {
                source_error(format!("{}: {e}", class.display()))
            })?;
            if entry.file_name().as_bytes().first() == Some(&b'.') {
                continue;
            }
            let path = class.join(entry.file_name());
            // sensors_add_hwmon_device
            let outcome = match realpath_no_symlink(&path.join("device")) {
                None => read_chip(&self.root, None, &path),
                Some(device) => {
                    let name = basename(device.as_os_str().as_bytes());
                    match read_chip(&self.root, Some((&device, &name)), &path) {
                        Outcome::Nothing => read_chip(
                            &self.root,
                            Some((&device, &name)),
                            &device,
                        ),
                        outcome => outcome,
                    }
                }
            };
            if let Outcome::Chip(chip) = outcome {
                chips.push(chip);
            }
        }
        chips.sort_by(|a, b| {
            a.name.cmp(&b.name).then_with(|| a.dir.cmp(&b.dir))
        });
        Ok(chips)
    }
}

enum Lookup {
    Value(Option<SensorValue>),
    Missing,
    Vanished,
}

fn index(chips: &[Chip]) -> HashMap<SensorId, Cached> {
    let mut cache = HashMap::new();
    for chip in chips {
        for entry in &chip.subfeatures {
            let id =
                SensorId::from_parts(chip.name.clone(), entry.name.clone());
            cache
                .entry(id)
                .and_modify(|cached| *cached = Cached::Ambiguous)
                .or_insert_with(|| Cached::File {
                    path: chip.dir.join(entry.name.as_str()),
                    scale: entry.subfeature.scale,
                });
        }
    }
    cache
}

/// libsensors returns an error from `sensors_read_one_sysfs_chip` when the bus type or attribute
/// directory cannot be read; it aborts its whole scan, we skip that hwmon device.
enum Outcome {
    Chip(Chip),
    Nothing,
    Failed,
}

/// `sensors_read_one_sysfs_chip`.
fn read_chip(
    root: &Path,
    device: Option<(&Path, &str)>,
    dir: &Path,
) -> Outcome {
    let Some(prefix) = read_attr(dir, "name")
    else {
        return Outcome::Nothing;
    };
    let address = match device {
        None => VIRTUAL,
        Some((path, name)) => match find_bus_type(root, path, name) {
            Ok(Some(address)) => address,
            Ok(None) => VIRTUAL,
            Err(()) => return Outcome::Failed,
        },
    };
    let Ok(subfeatures) = read_subfeatures(dir)
    else {
        return Outcome::Failed;
    };
    if subfeatures.is_empty() {
        return Outcome::Nothing;
    }
    let Ok(name) = ChipName::try_make(chip_name(&prefix, address))
    else {
        return Outcome::Failed;
    };
    Outcome::Chip(Chip {
        name,
        dir: dir.to_path_buf(),
        subfeatures,
    })
}

/// `sensors_read_dynamic_chip`: recognized, readable regular files, in (feature type, channel, name) order.
fn read_subfeatures(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut seen = HashSet::new();
    let mut found: Vec<(Kind, i64, Entry)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry
        else {
            continue;
        };
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string()
        else {
            continue;
        };
        let Some((name, kind)) = SubfeatureName::recognized(name)
        else {
            continue;
        };
        let Ok(metadata) = fs::metadata(entry.path())
        else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let feature = kind.feature_type();
        let number = i64::from(kind.number)
            - i64::from(matches!(
                feature,
                FAN | TEMP | POWER | ENERGY | CURR | HUMIDITY | reading::PWM
            ));
        if !(0..1024).contains(&number) || !seen.insert((kind.code, number)) {
            continue;
        }
        if metadata.permissions().mode() & 0o400 == 0 {
            continue;
        }
        let subfeature = describe(&name, kind);
        found.push((kind, number, Entry { name, subfeature }));
    }
    found.sort_by(|(ka, na, ea), (kb, nb, eb)| {
        (ka.feature_type(), na, &ea.name).cmp(&(
            kb.feature_type(),
            nb,
            &eb.name,
        ))
    });
    Ok(found.into_iter().map(|(_, _, entry)| entry).collect())
}

/// `sysfs_read_attr`: the first line (at most `ATTR_MAX - 1` bytes) without its last byte.
fn read_attr(
    dir: &Path,
    attr: &str,
) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(dir.join(attr))
        .ok()?
        .take(ATTR_MAX - 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
        bytes.truncate(end + 1);
    }
    if let Some(end) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(end);
    }
    bytes.pop();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `sensors_get_label` without sensors.conf: `<feature>_label`, else the feature name.
fn read_label(
    dir: &Path,
    feature: &str,
) -> String {
    let mut bytes = Vec::new();
    let read = File::open(dir.join(format!("{feature}_label")))
        .and_then(|f| f.take(LABEL_MAX).read_to_end(&mut bytes));
    if !matches!(read, Ok(n) if n > 0) {
        return feature.into();
    }
    if let Some(end) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(end);
    }
    String::from_utf8_lossy(&bytes).trim().into()
}

/// `sensors_read_sysfs_attr`: fscanf `%lf`, then divide by the type's scaling. Unparseable or non-finite = unavailable.
fn read_value(
    path: &Path,
    scale: f64,
) -> io::Result<Option<SensorValue>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(ATTR_MAX).read_to_end(&mut bytes)?;
    Ok(leading_float(&bytes)
        .and_then(|v| SensorValue::try_make(v / scale).ok()))
}

/// The longest prefix strtod accepts after leading whitespace (decimal, `inf`, `nan`).
fn leading_float(bytes: &[u8]) -> Option<f64> {
    let mut at = bytes.iter().take_while(|b| is_c_space(**b)).count();
    let start = at;
    if matches!(bytes.get(at), Some(b'+' | b'-')) {
        at += 1;
    }
    let rest = &bytes[at..];
    let word = |w: &str| {
        rest.len() >= w.len()
            && rest[..w.len()].eq_ignore_ascii_case(w.as_bytes())
    };
    let negative = bytes.get(start) == Some(&b'-');
    if word("nan") {
        return Some(f64::NAN);
    }
    if word("inf") {
        return Some(if negative {
            f64::NEG_INFINITY
        }
        else {
            f64::INFINITY
        });
    }
    let digits = |at: &mut usize| {
        let from = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at - from
    };
    let mut mantissa = digits(&mut at);
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        mantissa += digits(&mut at);
    }
    if mantissa == 0 {
        return None;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let mut exponent = at + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        if digits(&mut exponent) > 0 {
            at = exponent;
        }
    }
    std::str::from_utf8(&bytes[start..at]).ok()?.parse().ok()
}
fn is_c_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// `realpath_no_symlink`: canonical target of `path` only when `path` is a symlink.
fn realpath_no_symlink(path: &Path) -> Option<PathBuf> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    fs::canonicalize(path).ok()
}
/// `strrchr(path, '/') + 1`.
fn basename(path: &[u8]) -> String {
    String::from_utf8_lossy(path.rsplit(|&b| b == b'/').next().unwrap_or(path))
        .into_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bus {
    Isa,
    Pci,
    I2c,
    Spi,
    Virtual,
    Acpi,
    Hid,
    Mdio,
    Scsi,
    Sdio,
}
/// `sensors_chip_name`'s bus type, `short` bus number and `int` address.
#[derive(Clone, Copy, Debug)]
struct Address {
    bus: Bus,
    nr: i16,
    addr: i32,
}
const VIRTUAL: Address = Address {
    bus: Bus::Virtual,
    nr: 0,
    addr: 0,
};

/// `sensors_snprintf_chip_name`.
fn chip_name(
    prefix: &str,
    a: Address,
) -> String {
    let addr = a.addr as u32;
    match a.bus {
        Bus::Isa => format!("{prefix}-isa-{addr:04x}"),
        Bus::Pci => format!("{prefix}-pci-{addr:04x}"),
        Bus::I2c => format!("{prefix}-i2c-{}-{addr:02x}", a.nr),
        Bus::Spi => format!("{prefix}-spi-{}-{addr:x}", a.nr),
        Bus::Virtual => format!("{prefix}-virtual-{addr:x}"),
        Bus::Acpi => format!("{prefix}-acpi-{addr:x}"),
        Bus::Hid => format!("{prefix}-hid-{}-{addr:x}", a.nr),
        Bus::Mdio => format!("{prefix}-mdio-{addr:x}"),
        Bus::Scsi => format!("{prefix}-scsi-{}-{addr:x}", a.nr),
        Bus::Sdio => format!(
            "{prefix}-sdio-{:x}:{:04x}:{:x}",
            i32::from(a.nr) as u32,
            (a.addr >> 3) as u32,
            a.addr & 0x7
        ),
    }
}

/// `find_bus_type`: classify the device, else follow its `device` link; `Ok(None)` = virtual.
fn find_bus_type(
    root: &Path,
    path: &Path,
    name: &str,
) -> Result<Option<Address>, ()> {
    let (mut path, mut name) = (path.to_path_buf(), name.to_owned());
    for _ in 0..MAX_CHAIN {
        let subsystem = match link_basename(&path.join("subsystem")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match link_basename(&path.join("bus")) {
                    Ok(target) => Some(target),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(_) => return Err(()),
                }
            }
            Ok(target) => Some(target),
            Err(_) => return Err(()),
        };
        if let Some(address) =
            classify_device(root, &name, subsystem.as_deref())
        {
            return Ok(Some(address));
        }
        let Some(next) = realpath_no_symlink(&path.join("device"))
        else {
            return Ok(None);
        };
        name = basename(next.as_os_str().as_bytes());
        path = next;
    }
    Ok(None)
}
fn link_basename(path: &Path) -> io::Result<String> {
    fs::read_link(path).map(|target| basename(target.as_os_str().as_bytes()))
}

/// `classify_device`, with each `sscanf` pattern reproduced by `Scan`.
fn classify_device(
    root: &Path,
    name: &str,
    subsystem: Option<&str>,
) -> Option<Address> {
    let is = |s: &str| subsystem == Some(s);
    let any = |s: &str| subsystem.is_none_or(|v| v == s);
    let mut scan = Scan::new(name);
    if any("i2c")
        && let Some(nr) = scan.int(10)
        && scan.literal("-")
        && let Some(addr) = scan.int(16)
    {
        let (nr, addr) = (nr as i16, addr as i32);
        if nr == 9191 {
            return Some(Address {
                bus: Bus::Isa,
                nr: 0,
                addr,
            });
        }
        let adapter = read_attr(
            &root.join(format!("class/i2c-adapter/i2c-{nr}/device")),
            "name",
        );
        let isa = adapter.is_some_and(|name| name.starts_with("ISA "));
        return Some(if isa {
            Address {
                bus: Bus::Isa,
                nr: 0,
                addr,
            }
        }
        else {
            Address {
                bus: Bus::I2c,
                nr,
                addr,
            }
        });
    }
    let mut scan = Scan::new(name);
    if any("spi")
        && scan.literal("spi")
        && let Some(nr) = scan.int(10)
        && scan.literal(".")
        && let Some(addr) = scan.int(10)
    {
        return Some(Address {
            bus: Bus::Spi,
            nr: nr as i16,
            addr: addr as i32,
        });
    }
    if any("pci")
        && let Some(
            [
                domain,
                bus,
                slot,
                function,
            ],
        ) = quad(name)
    {
        let addr = (domain << 16)
            .wrapping_add(bus << 8)
            .wrapping_add(slot << 3)
            .wrapping_add(function);
        return Some(Address {
            bus: Bus::Pci,
            nr: 0,
            addr,
        });
    }
    if any("platform") || is("of_platform") {
        let mut scan = Scan::new(name);
        let addr = if scan.set(
            |b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
            usize::MAX,
        ) && scan.set(|b| b == b'.' || b == b':', 1)
            && let Some(addr) = scan.int(10)
        {
            addr as i32
        }
        else if let Some(addr) = Scan::new(name).int(16) {
            addr as i32
        }
        else {
            0
        };
        return Some(Address {
            bus: Bus::Isa,
            nr: 0,
            addr,
        });
    }
    if is("acpi") {
        return Some(Address {
            bus: Bus::Acpi,
            nr: 0,
            addr: 0,
        });
    }
    if is("hid")
        && let Some(
            [
                bus,
                _vendor,
                _product,
                id,
            ],
        ) = quad(name)
    {
        return Some(Address {
            bus: Bus::Hid,
            nr: bus as i16,
            addr: id,
        });
    }
    if is("mdio_bus") {
        let mut scan = Scan::new(name);
        let addr = if scan.set(|b| b != b':', usize::MAX)
            && scan.literal(":")
            && let Some(addr) = scan.int(10)
        {
            addr as i32
        }
        else {
            0
        };
        return Some(Address {
            bus: Bus::Mdio,
            nr: 0,
            addr,
        });
    }
    let mut scan = Scan::new(name);
    if is("scsi")
        && let Some(host) = scan.int(10)
        && scan.literal(":")
        && let Some(channel) = scan.int(10)
        && scan.literal(":")
        && let Some(target) = scan.int(10)
        && scan.literal(":")
        && let Some(lun) = scan.int(16)
    {
        let addr = ((channel as i32) << 8)
            .wrapping_add((target as i32) << 4)
            .wrapping_add(lun as i32);
        return Some(Address {
            bus: Bus::Scsi,
            nr: host as i16,
            addr,
        });
    }
    let mut scan = Scan::new(name);
    if is("sdio")
        && scan.literal("mmc")
        && let Some(host) = scan.int(16)
        && scan.literal(":")
        && let Some(slot) = scan.int(16)
        && scan.literal(":")
        && let Some(function) = scan.int(16)
    {
        return Some(Address {
            bus: Bus::Sdio,
            nr: host as i16,
            addr: ((slot as i32) << 3).wrapping_add(function as i32),
        });
    }
    None
}
/// `"%x:%x:%x.%x"` as `int`s.
fn quad(name: &str) -> Option<[i32; 4]> {
    let mut scan = Scan::new(name);
    let a = scan.int(16)?;
    if !scan.literal(":") {
        return None;
    }
    let b = scan.int(16)?;
    if !scan.literal(":") {
        return None;
    }
    let c = scan.int(16)?;
    if !scan.literal(".") {
        return None;
    }
    let d = scan.int(16)?;
    Some([
        a as i32,
        b as i32,
        c as i32,
        d as i32,
    ])
}

/// Just enough of `sscanf` for `classify_device`'s patterns.
struct Scan<'a> {
    text: &'a [u8],
    at: usize,
}
impl<'a> Scan<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            at: 0,
        }
    }
    /// `%d`/`%x`: skip blanks, optional sign, optional `0x` for hex, at least one digit.
    fn int(
        &mut self,
        radix: u32,
    ) -> Option<i64> {
        let mut at = self.at
            + self.text[self.at..]
                .iter()
                .take_while(|b| is_c_space(**b))
                .count();
        let negative = match self.text.get(at) {
            Some(b'-') => {
                at += 1;
                true
            }
            Some(b'+') => {
                at += 1;
                false
            }
            _ => false,
        };
        if radix == 16
            && self.text.get(at) == Some(&b'0')
            && matches!(self.text.get(at + 1), Some(b'x' | b'X'))
            && self.text.get(at + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            at += 2;
        }
        let start = at;
        let mut value: i64 = 0;
        while let Some(digit) =
            self.text.get(at).and_then(|&b| (b as char).to_digit(radix))
        {
            value = value
                .saturating_mul(i64::from(radix))
                .saturating_add(i64::from(digit));
            at += 1;
        }
        if at == start {
            return None;
        }
        self.at = at;
        Some(if negative {
            value.wrapping_neg()
        }
        else {
            value
        })
    }
    fn literal(
        &mut self,
        text: &str,
    ) -> bool {
        if !self.text[self.at..].starts_with(text.as_bytes()) {
            return false;
        }
        self.at += text.len();
        true
    }
    /// `%*[set]` with a maximum width; matches at least one byte.
    fn set(
        &mut self,
        accept: impl Fn(u8) -> bool,
        width: usize,
    ) -> bool {
        let count = self.text[self.at..]
            .iter()
            .take(width)
            .take_while(|b| accept(**b))
            .count();
        self.at += count;
        count > 0
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{
        BTreeMap,
        BTreeSet,
    };
    use std::os::unix::fs::{
        PermissionsExt,
        symlink,
    };
    use std::path::{
        Path,
        PathBuf,
    };
    use std::sync::atomic::{
        AtomicUsize,
        Ordering,
    };
    use std::sync::mpsc;
    use std::time::Duration;
    use std::{
        fs,
        thread,
    };

    use super::Hwmon;
    use crate::os::SensorBackend;
    use crate::sensors::Source;
    use crate::sensors::binding::SensorValue;
    use crate::sensors::config::{
        Config,
        SourceKind,
    };
    use crate::sensors::lmsensors::parse;
    use crate::sensors::reading::{
        Reading,
        SensorId,
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vu1ctl-sensors-{label}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn id(text: &str) -> SensorId {
        text.parse().unwrap()
    }
    fn find<'a>(
        readings: &'a [Reading],
        text: &str,
    ) -> &'a Reading {
        readings
            .iter()
            .find(|r| r.id.to_string() == text)
            .unwrap_or_else(|| panic!("{text} missing"))
    }
    fn value(raw: f64) -> SensorValue {
        SensorValue::try_make(raw).unwrap()
    }
    fn close(
        actual: Option<SensorValue>,
        expected: f64,
    ) -> bool {
        actual.is_some_and(|v| (v.raw() - expected).abs() < 1e-9)
    }

    /// A synthetic sysfs tree shaped like the kernel's: real directories, relative `device` and `subsystem` symlinks.
    struct Tree(TempDir);
    impl Tree {
        fn new(label: &str) -> Self {
            Self(TempDir::new(label))
        }
        fn root(&self) -> &Path {
            &self.0.0
        }
        fn dir(
            &self,
            rel: &str,
        ) -> PathBuf {
            let path = self.root().join(rel);
            fs::create_dir_all(&path).unwrap();
            path
        }
        fn file(
            &self,
            rel: &str,
            contents: &str,
        ) {
            let path = self.root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        /// Symlink `rel` → `target` (relative to the root), written as a relative link like sysfs does.
        fn link(
            &self,
            rel: &str,
            target: &str,
        ) {
            let path = self.root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let depth = Path::new(rel).parent().unwrap().components().count();
            symlink(format!("{}{target}", "../".repeat(depth)), path).unwrap();
        }
        fn device(
            &self,
            rel: &str,
            subsystem: &str,
        ) {
            self.dir(rel);
            self.dir(subsystem);
            self.link(&format!("{rel}/subsystem"), subsystem);
        }
        fn class_device(
            &self,
            rel: &str,
            class: &str,
            parent: &str,
        ) {
            self.device(rel, class);
            self.link(&format!("{rel}/device"), parent);
        }
        /// `<parent>/hwmon/hwmonN` (or a virtual one) linked from `class/hwmon/hwmonN`.
        fn hwmon(
            &self,
            n: u32,
            parent: Option<&str>,
            name: Option<&str>,
            attributes: &[(&str, &str)],
        ) -> PathBuf {
            let rel = match parent {
                Some(parent) => format!("{parent}/hwmon/hwmon{n}"),
                None => format!("devices/virtual/hwmon/hwmon{n}"),
            };
            let path = self.dir(&rel);
            if let Some(name) = name {
                self.file(&format!("{rel}/name"), &format!("{name}\n"));
            }
            for (attribute, value) in attributes {
                self.file(&format!("{rel}/{attribute}"), &format!("{value}\n"));
            }
            if let Some(parent) = parent {
                self.link(&format!("{rel}/device"), parent);
            }
            self.link(&format!("{rel}/subsystem"), "class/hwmon");
            self.link(&format!("class/hwmon/hwmon{n}"), &rel);
            path
        }
    }

    const K10TEMP: &str = "devices/pci0000:00/0000:00:18.3";
    const NCT: &str = "devices/platform/nct6775.656";

    fn machine() -> Tree {
        let tree = Tree::new("hwmon");
        tree.device(K10TEMP, "bus/pci");
        tree.hwmon(
            0,
            Some(K10TEMP),
            Some("k10temp"),
            &[
                ("temp1_input", "42750"),
                ("temp1_label", "Tctl"),
                ("temp3_input", "38500"),
                ("temp3_label", "Tccd1"),
            ],
        );

        tree.device("devices/pci0000:00/0000:00:01.1/0000:01:00.0", "bus/pci");
        tree.class_device(
            "devices/pci0000:00/0000:00:01.1/0000:01:00.0/nvme/nvme0",
            "class/nvme",
            "devices/pci0000:00/0000:00:01.1/0000:01:00.0",
        );
        tree.hwmon(
            1,
            Some("devices/pci0000:00/0000:00:01.1/0000:01:00.0/nvme/nvme0"),
            Some("nvme"),
            &[
                ("temp1_input", "41850"),
                ("temp1_max", "81850"),
                ("temp1_label", "Composite"),
            ],
        );

        tree.device(NCT, "bus/platform");
        let nct = tree.hwmon(
            2,
            Some(NCT),
            Some("nct6798"),
            &[
                ("in0_input", "1250"),
                ("in0_alarm", "0"),
                ("fan1_input", "1200"),
                ("fan2_input", "900"),
                ("temp1_input", "30000"),
                ("temp1_label", "SYSTIN"),
                ("temp1_foo", "1"),
                ("pwm1", "255"),
                ("pwm1_enable", "2"),
                ("cpu0_vid", "1100"),
                ("intrusion0_alarm", "1"),
                ("beep_enable", "0"),
                ("temp0_input", "1"),
                ("uevent", "DRIVER=nct6775"),
            ],
        );
        fs::set_permissions(
            nct.join("fan2_input"),
            fs::Permissions::from_mode(0o200),
        )
        .unwrap();
        fs::create_dir(nct.join("power")).unwrap();

        tree.device("devices/pci0000:00/0000:00:14.0/i2c-1", "bus/i2c");
        tree.file(
            "devices/pci0000:00/0000:00:14.0/i2c-1/name",
            "SMBus I801 adapter at efa0\n",
        );
        tree.link(
            "class/i2c-adapter/i2c-1/device",
            "devices/pci0000:00/0000:00:14.0/i2c-1",
        );
        tree.device("devices/pci0000:00/0000:00:14.0/i2c-1/1-0051", "bus/i2c");
        tree.hwmon(
            3,
            Some("devices/pci0000:00/0000:00:14.0/i2c-1/1-0051"),
            Some("spd5118"),
            &[("temp1_input", "35250")],
        );

        tree.device("devices/isa/i2c-2", "bus/i2c");
        tree.file("devices/isa/i2c-2/name", "ISA main adapter\n");
        tree.link("class/i2c-adapter/i2c-2/device", "devices/isa/i2c-2");
        tree.device("devices/isa/i2c-2/2-0290", "bus/i2c");
        tree.hwmon(
            4,
            Some("devices/isa/i2c-2/2-0290"),
            Some("w83627hf"),
            &[("in1_input", "3300")],
        );

        tree.device("devices/LNXSYSTM:00/LNXSYBUS:01/LNXTHERM:00", "bus/acpi");
        tree.class_device(
            "devices/virtual/thermal/thermal_zone0",
            "class/thermal",
            "devices/LNXSYSTM:00/LNXSYBUS:01/LNXTHERM:00",
        );
        tree.hwmon(
            5,
            Some("devices/virtual/thermal/thermal_zone0"),
            Some("acpitz"),
            &[("temp1_input", "16800")],
        );

        let hid = "devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.2/0003:046D:C547.0005";
        tree.device(hid, "bus/hid");
        tree.class_device(
            &format!("{hid}/power_supply/hidpp_battery_0"),
            "class/power_supply",
            hid,
        );
        tree.hwmon(
            6,
            Some(&format!("{hid}/power_supply/hidpp_battery_0")),
            Some("hidpp_battery_0"),
            &[("in0_input", "3900")],
        );

        tree.hwmon(
            7,
            None,
            Some("dell_ddv"),
            &[
                ("temp1_input", "40000"),
                ("fan1_input", "0"),
            ],
        );

        // Attributes on the device itself: the hwmon directory has no `name`.
        tree.device("devices/platform/coretemp.0", "bus/platform");
        tree.file("devices/platform/coretemp.0/name", "coretemp\n");
        tree.file("devices/platform/coretemp.0/temp2_input", "51000\n");
        tree.file("devices/platform/coretemp.0/temp2_label", "Core 0\n");
        tree.hwmon(8, Some("devices/platform/coretemp.0"), None, &[]);

        tree.device("devices/pci0000:00/0000:00:03.1/0000:03:00.0", "bus/pci");
        tree.hwmon(
            9,
            Some("devices/pci0000:00/0000:00:03.1/0000:03:00.0"),
            Some("amdgpu"),
            &[
                ("power1_average", "15000000"),
                ("power1_cap", "200000000"),
                ("freq1_input", "500000000"),
                ("power1_label", "PPT"),
            ],
        );

        // A chip without subfeatures is discarded.
        tree.hwmon(10, Some(NCT), Some("empty"), &[("uevent", "")]);
        tree.file("class/hwmon/.hidden", "");
        tree
    }

    #[test]
    fn hwmon_names_scales_and_labels_like_libsensors() {
        let tree = machine();
        let readings = Hwmon::new(tree.root().to_path_buf()).list().unwrap();
        let chips: BTreeSet<_> = readings
            .iter()
            .map(|r| r.id.chip().as_str().to_owned())
            .collect();
        assert_eq!(
            chips,
            [
                "k10temp-pci-00c3",
                "nvme-pci-0100",
                "nct6798-isa-0290",
                "spd5118-i2c-1-51",
                "w83627hf-isa-0290",
                "acpitz-acpi-0",
                "hidpp_battery_0-hid-3-5",
                "dell_ddv-virtual-0",
                "coretemp-isa-0000",
                "amdgpu-pci-0300"
            ]
            .map(str::to_owned)
            .into()
        );
        let mut sorted =
            readings.iter().map(|r| r.id.chip()).collect::<Vec<_>>();
        sorted.dedup();
        assert!(sorted.is_sorted(), "chips sorted by name: {sorted:?}");

        let tctl = find(&readings, "k10temp-pci-00c3/temp1_input");
        assert_eq!(
            (
                tctl.label.as_str(),
                tctl.value.map(SensorValue::raw),
                tctl.unit
            ),
            ("Tctl", Some(42.75), "°C")
        );
        assert_eq!(
            find(&readings, "k10temp-pci-00c3/temp3_input").label,
            "Tccd1"
        );
        assert!(close(
            find(&readings, "nct6798-isa-0290/in0_input").value,
            1.25
        ));
        assert_eq!(find(&readings, "nct6798-isa-0290/in0_input").label, "in0");
        assert_eq!(
            find(&readings, "nct6798-isa-0290/fan1_input").value,
            Some(value(1200.0))
        );
        assert!(close(find(&readings, "nct6798-isa-0290/pwm1").value, 100.0));
        assert_eq!(
            find(&readings, "nct6798-isa-0290/pwm1_enable").value,
            Some(value(2.0))
        );
        assert!(close(
            find(&readings, "nct6798-isa-0290/cpu0_vid").value,
            1.1
        ));
        assert_eq!(
            find(&readings, "amdgpu-pci-0300/power1_average").value,
            Some(value(15.0))
        );
        assert_eq!(
            find(&readings, "amdgpu-pci-0300/power1_cap").value,
            Some(value(200.0))
        );
        assert_eq!(
            find(&readings, "amdgpu-pci-0300/power1_average").label,
            "PPT"
        );
        assert_eq!(
            find(&readings, "amdgpu-pci-0300/freq1_input").value,
            Some(value(5e8))
        );
        assert_eq!(
            find(&readings, "coretemp-isa-0000/temp2_input").label,
            "Core 0"
        );
        assert!(close(
            find(&readings, "hidpp_battery_0-hid-3-5/in0_input").value,
            3.9
        ));

        let nct: Vec<_> = readings
            .iter()
            .filter(|r| r.id.chip().as_str() == "nct6798-isa-0290")
            .map(|r| r.id.subfeature().as_str())
            .collect();
        assert_eq!(
            nct,
            [
                "in0_alarm",
                "in0_input",
                "fan1_input",
                "temp1_input",
                "pwm1",
                "pwm1_enable",
                "cpu0_vid",
                "intrusion0_alarm",
                "beep_enable"
            ],
            "unreadable fan2_input, unknown temp1_foo, channel temp0 and directories are skipped"
        );
    }

    #[test]
    fn hwmon_samples_only_requested_files_and_survives_renumbering() {
        let tree = machine();
        let mut hwmon = Hwmon::new(tree.root().to_path_buf());
        let ids: BTreeSet<_> = [
            "k10temp-pci-00c3/temp1_input",
            "nct6798-isa-0290/fan1_input",
            "nope-isa-0000/temp1_input",
        ]
        .map(id)
        .into();
        let values = hwmon.sample(&ids).unwrap();
        assert_eq!(
            values,
            BTreeMap::from([
                (id("k10temp-pci-00c3/temp1_input"), Some(value(42.75))),
                (id("nct6798-isa-0290/fan1_input"), Some(value(1200.0)))
            ])
        );

        // An unrequested attribute becomes a FIFO: opening it would block, so sampling must not touch it.
        let fifo = tree.root().join(format!("{NCT}/hwmon/hwmon2/temp1_input"));
        fs::remove_file(&fifo).unwrap();
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let values = hwmon.sample(&ids);
            tx.send(values.map(|v| v.len())).unwrap();
            hwmon
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("sample read an unrequested file")
                .unwrap(),
            2
        );
        let mut hwmon = handle.join().unwrap();

        // Driver reload: hwmon0 disappears and comes back as hwmon11 with a new value.
        fs::remove_file(tree.root().join("class/hwmon/hwmon0")).unwrap();
        fs::remove_dir_all(tree.root().join(format!("{K10TEMP}/hwmon/hwmon0")))
            .unwrap();
        tree.hwmon(
            11,
            Some(K10TEMP),
            Some("k10temp"),
            &[("temp1_input", "50000")],
        );
        let one: BTreeSet<_> = [id("k10temp-pci-00c3/temp1_input")].into();
        assert_eq!(
            hwmon.sample(&one).unwrap(),
            BTreeMap::from([
                (id("k10temp-pci-00c3/temp1_input"), Some(value(50.0)))
            ])
        );

        // A new chip appearing later is found by the one re-enumeration a missing id triggers.
        tree.hwmon(12, None, Some("late"), &[("temp1_input", "1000")]);
        let late: BTreeSet<_> = [id("late-virtual-0/temp1_input")].into();
        assert_eq!(
            hwmon.sample(&late).unwrap(),
            BTreeMap::from([
                (id("late-virtual-0/temp1_input"), Some(value(1.0)))
            ])
        );

        // Two virtual chips with the same prefix share ids: listed twice, sampled as unavailable.
        tree.hwmon(13, None, Some("late"), &[("temp1_input", "2000")]);
        assert_eq!(
            hwmon
                .list()
                .unwrap()
                .iter()
                .filter(|r| r.id.chip().as_str() == "late-virtual-0")
                .count(),
            2
        );
        assert_eq!(
            hwmon.sample(&late).unwrap(),
            BTreeMap::from([(id("late-virtual-0/temp1_input"), None)])
        );

        // Unreadable values are unavailable, not errors.
        tree.file(&format!("{K10TEMP}/hwmon/hwmon11/temp1_input"), "garbage\n");
        assert_eq!(
            hwmon.sample(&one).unwrap(),
            BTreeMap::from([(id("k10temp-pci-00c3/temp1_input"), None)])
        );
    }

    #[test]
    fn hwmon_reports_a_missing_tree() {
        let dir = TempDir::new("nosysfs");
        let mut config = Config::default();
        config.sysfs_root = dir.0.join("absent");
        let mut source = Source::from_config(&config, SourceKind::Hwmon);
        assert_eq!(source.kind(), SourceKind::Hwmon);
        assert_eq!(source.list().unwrap_err().code, "sensor_source");
        assert_eq!(
            source
                .sample(&[id("a-isa-0000/temp1_input")].into())
                .unwrap_err()
                .code,
            "sensor_source"
        );
        fs::create_dir_all(dir.0.join("empty/class/hwmon")).unwrap();
        assert_eq!(
            Hwmon::new(dir.0.join("empty")).list().unwrap_err().code,
            "sensor_source"
        );
    }

    #[test]
    fn both_sources_produce_the_same_identifiers() {
        let tree = Tree::new("pair");
        tree.device(K10TEMP, "bus/pci");
        tree.hwmon(
            0,
            Some(K10TEMP),
            Some("k10temp"),
            &[
                ("temp1_input", "42750"),
                ("temp1_label", "Tctl"),
            ],
        );
        tree.device(NCT, "bus/platform");
        tree.hwmon(
            1,
            Some(NCT),
            Some("nct6798"),
            &[
                ("in0_input", "1250"),
                ("in0_max", "1744"),
                ("in0_alarm", "0"),
                ("fan1_input", "1200"),
                ("temp1_input", "30000"),
                ("temp1_label", "SYSTIN"),
                ("pwm1", "255"),
                ("pwm1_enable", "2"),
            ],
        );
        tree.hwmon(2, None, Some("dell_ddv"), &[("temp1_input", "40000")]);
        let sensors = r#"{"dell_ddv-virtual-0":{"Adapter":"Virtual device","temp1":{"temp1_input":40.000000}},"k10temp-pci-00c3":{"Adapter":"PCI adapter","Tctl":{"temp1_input":42.750000}},"nct6798-isa-0290":{"Adapter":"ISA adapter","in0":{"in0_input":1.250000,"in0_max":1.744000,"in0_alarm":0.000000},"fan1":{"fan1_input":1200.000000},"SYSTIN":{"temp1_input":30.000000},"pwm1":{"pwm1":100.000000,"pwm1_enable":2.000000}}}"#;
        let piped = parse(sensors.as_bytes()).unwrap();
        let direct = Hwmon::new(tree.root().to_path_buf()).list().unwrap();
        let ids = |readings: &[Reading]| {
            readings
                .iter()
                .map(|r| r.id.clone())
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(ids(&piped), ids(&direct));
        for reading in &direct {
            let other = find(&piped, &reading.id.to_string());
            assert_eq!(
                (
                    &reading.label,
                    reading.unit,
                    reading.quantity,
                    reading.measurement
                ),
                (&other.label, other.unit, other.quantity, other.measurement)
            );
            assert!(
                close(reading.value, other.value.unwrap().raw()),
                "{}: {:?} vs {:?}",
                reading.id,
                reading.value,
                other.value
            );
        }
    }
}
