//! One file out of a zip archive held in memory: stored or deflated, without
//! ZIP64 or encryption, as PawnIO.Modules publishes its signed modules.
use std::io::Read;

use flate2::read::DeflateDecoder;

const END_OF_DIRECTORY: u32 = 0x0605_4b50;
const DIRECTORY_ENTRY: u32 = 0x0201_4b50;
const LOCAL_HEADER: u32 = 0x0403_4b50;
/// The end of central directory record without its comment.
const END_SIZE: usize = 22;
const ENTRY_SIZE: usize = 46;
const LOCAL_SIZE: usize = 30;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;
const ENCRYPTED: u16 = 1;

fn u16_at(
    bytes: &[u8],
    at: usize,
) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(
    bytes: &[u8],
    at: usize,
) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn invalid(what: &str) -> String {
    format!("not a readable zip archive: {what}")
}

/// The content of the member called `name` in `archive`.
pub fn extract(
    archive: &[u8],
    name: &str,
) -> Result<Vec<u8>, String> {
    // The end record is last, followed by a comment of at most 64 KiB.
    let floor = archive
        .len()
        .saturating_sub(END_SIZE + usize::from(u16::MAX));
    let end = (floor..=archive.len().saturating_sub(END_SIZE))
        .rev()
        .find(|&at| u32_at(archive, at) == Some(END_OF_DIRECTORY))
        .ok_or_else(|| invalid("no end of central directory"))?;
    let entries =
        u16_at(archive, end + 10).ok_or_else(|| invalid("short end"))?;
    let mut at =
        u32_at(archive, end + 16).ok_or_else(|| invalid("short end"))? as usize;
    for _ in 0..entries {
        if u32_at(archive, at) != Some(DIRECTORY_ENTRY) {
            return Err(invalid("bad central directory entry"));
        }
        let field = |offset| u16_at(archive, at + offset);
        let (
            Some(flags),
            Some(method),
            Some(name_length),
            Some(extra),
            Some(comment),
        ) = (field(8), field(10), field(28), field(30), field(32))
        else {
            return Err(invalid("short central directory entry"));
        };
        let (Some(compressed), Some(size), Some(local)) = (
            u32_at(archive, at + 20),
            u32_at(archive, at + 24),
            u32_at(archive, at + 42),
        )
        else {
            return Err(invalid("short central directory entry"));
        };
        let start = at + ENTRY_SIZE;
        let entry_name = archive
            .get(start..start + usize::from(name_length))
            .ok_or_else(|| invalid("short entry name"))?;
        if entry_name == name.as_bytes() {
            if flags & ENCRYPTED != 0 {
                return Err(format!("{name} is encrypted"));
            }
            return member(
                archive,
                local as usize,
                compressed as usize,
                size as usize,
                method,
            )
            .map_err(|what| format!("{name}: {}", invalid(&what)));
        }
        at = start
            + usize::from(name_length)
            + usize::from(extra)
            + usize::from(comment);
    }
    Err(format!("{name} is not in the archive"))
}

/// The data whose local header is at `local`, `compressed` bytes long and
/// `size` bytes once inflated.
fn member(
    archive: &[u8],
    local: usize,
    compressed: usize,
    size: usize,
    method: u16,
) -> Result<Vec<u8>, String> {
    if u32_at(archive, local) != Some(LOCAL_HEADER) {
        return Err("bad local header".to_owned());
    }
    let (Some(name_length), Some(extra)) =
        (u16_at(archive, local + 26), u16_at(archive, local + 28))
    else {
        return Err("short local header".to_owned());
    };
    let start =
        local + LOCAL_SIZE + usize::from(name_length) + usize::from(extra);
    let data = archive
        .get(start..start + compressed)
        .ok_or("data past the end")?;
    let content = match method {
        STORED => data.to_vec(),
        DEFLATED => {
            let mut content = Vec::with_capacity(size);
            // One byte more than declared shows a lying size.
            DeflateDecoder::new(data)
                .take(size as u64 + 1)
                .read_to_end(&mut content)
                .map_err(|e| format!("cannot inflate: {e}"))?;
            content
        }
        other => return Err(format!("compression method {other}")),
    };
    if content.len() != size {
        return Err(format!(
            "{} bytes, not the declared {size}",
            content.len()
        ));
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    use super::extract;

    /// A zip archive of `(name, content, deflated)` members.
    fn archive(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for &(name, content, deflated) in members {
            let data = if deflated {
                let mut encoder =
                    DeflateEncoder::new(Vec::new(), Compression::best());
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            }
            else {
                content.to_vec()
            };
            let method: u16 = if deflated { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([
                20,
                0,
                0,
                0,
            ]);
            out.extend(method.to_le_bytes());
            out.extend([0; 8]); // time, date, CRC (not checked)
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((content.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&data);
            directory.extend(0x0201_4b50u32.to_le_bytes());
            directory.extend([
                20,
                0,
                20,
                0,
                0,
                0,
            ]);
            directory.extend(method.to_le_bytes());
            directory.extend([0; 8]);
            directory.extend((data.len() as u32).to_le_bytes());
            directory.extend((content.len() as u32).to_le_bytes());
            directory.extend((name.len() as u16).to_le_bytes());
            directory.extend([0; 12]); // extra, comment, disk, attributes
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend(&directory);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0; 4]);
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    #[test]
    fn stored_and_deflated_members_come_out_whole() {
        let module = b"signed module ".repeat(500);
        let zip = archive(&[
            ("COPYING", b"license text", false),
            ("IntelMSR.bin", &module, true),
        ]);
        assert_eq!(extract(&zip, "IntelMSR.bin").unwrap(), module);
        assert_eq!(extract(&zip, "COPYING").unwrap(), b"license text");
        let error = extract(&zip, "AMDFamily17.bin").unwrap_err();
        assert!(error.contains("not in the archive"), "{error}");
    }

    #[test]
    fn damaged_archives_are_refused_not_overrun() {
        let zip = archive(&[("IntelMSR.bin", &[7u8; 4096], true)]);
        // Cut anywhere: an error, never a panic or a short member.
        for length in 0..zip.len() {
            assert!(extract(&zip[..length], "IntelMSR.bin").is_err());
        }
        assert!(extract(b"not a zip at all", "IntelMSR.bin").is_err());
    }
}
