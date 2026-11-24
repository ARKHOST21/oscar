//! Reading skill archives (`.zip`, `.tar`, `.tar.gz`/`.tgz`) into memory,
//! defensively: nothing is written to disk here, and an archive is refused
//! rather than half-read when it breaks a rule.
//!
//! - Paths must be relative and stay inside the archive: no absolute paths,
//!   no `..`, no drive letters or NUL bytes.
//! - Only regular files and directories: symlinks, hard links, devices and
//!   FIFOs are refused (a link could point outside the skill).
//! - Size bombs: the total and per-file uncompressed sizes and the number of
//!   entries are capped while decompressing, whatever the headers claim.
//! - Encrypted and ZIP64 archives are refused.

use flate2::read::{DeflateDecoder, GzDecoder};
use std::io::Read;

/// Limits applied while reading.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: usize,
    pub max_file: u64,
    pub max_total: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 1000,
            max_file: 2 * 1024 * 1024,
            max_total: 16 * 1024 * 1024,
        }
    }
}

/// One regular file from an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Relative path with `/` separators.
    pub path: String,
    pub bytes: Vec<u8>,
    /// The archive marked it executable.
    pub executable: bool,
}

/// Which kind of archive `name` (a URL or file name) is, by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Zip,
    Tar,
    TarGz,
}

impl Kind {
    pub fn of(name: &str) -> Option<Self> {
        let lower = name
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if lower.ends_with(".zip") {
            Some(Self::Zip)
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if lower.ends_with(".tar") {
            Some(Self::Tar)
        } else {
            None
        }
    }

    /// Recognise an archive by its first bytes.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
            Some(Self::Zip)
        } else if bytes.starts_with(&[0x1f, 0x8b]) {
            Some(Self::TarGz)
        } else if bytes.len() > 262 && &bytes[257..262] == b"ustar" {
            Some(Self::Tar)
        } else {
            None
        }
    }
}

/// Read every regular file of an archive.
pub fn read(kind: Kind, bytes: &[u8], limits: Limits) -> Result<Vec<Entry>, String> {
    match kind {
        Kind::Zip => read_zip(bytes, limits),
        Kind::Tar => read_tar(bytes, limits),
        Kind::TarGz => {
            // The decompressed stream is capped too: a tar of size bombs
            // stops at the total limit plus headers.
            let cap = limits.max_total + (limits.max_entries as u64 + 2) * 1024;
            let mut out = Vec::new();
            GzDecoder::new(bytes)
                .take(cap + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("not a valid gzip stream: {e}"))?;
            if out.len() as u64 > cap {
                return Err(format!(
                    "the archive unpacks to more than {} MiB",
                    limits.max_total / (1024 * 1024)
                ));
            }
            read_tar(&out, limits)
        }
    }
}

/// A safe relative path, or why not. Backslashes count as separators.
pub fn clean_path(raw: &str) -> Result<String, String> {
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains('\0') {
        return Err(format!("unsafe path in archive: {raw:?}"));
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("path escapes the archive: {raw:?}")),
            p if p.contains(':') => return Err(format!("unsafe path in archive: {raw:?}")),
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err(format!("empty path in archive: {raw:?}"));
    }
    Ok(parts.join("/"))
}

struct Budget {
    limits: Limits,
    entries: usize,
    total: u64,
}

impl Budget {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            entries: 0,
            total: 0,
        }
    }

    fn entry(&mut self) -> Result<(), String> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(format!(
                "the archive has more than {} entries",
                self.limits.max_entries
            ));
        }
        Ok(())
    }

    /// Read at most the per-file and remaining total budget from `reader`.
    fn take(&mut self, path: &str, reader: impl Read) -> Result<Vec<u8>, String> {
        let room = self
            .limits
            .max_file
            .min(self.limits.max_total.saturating_sub(self.total));
        let mut out = Vec::new();
        reader
            .take(room + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("{path}: {e}"))?;
        if out.len() as u64 > room {
            return Err(if out.len() as u64 > self.limits.max_file {
                format!("{path} is larger than {} KiB", self.limits.max_file / 1024)
            } else {
                format!(
                    "the archive unpacks to more than {} MiB",
                    self.limits.max_total / (1024 * 1024)
                )
            });
        }
        self.total += out.len() as u64;
        Ok(out)
    }
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "truncated zip".to_string())
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated zip".to_string())
}

fn read_zip(bytes: &[u8], limits: Limits) -> Result<Vec<Entry>, String> {
    // The end-of-central-directory record is in the last 64 KiB + 22 bytes.
    let floor = bytes.len().saturating_sub(65_557);
    let eocd = (floor..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..].starts_with(b"PK\x05\x06"))
        .ok_or("not a zip archive (no central directory)")?;
    let count = u16_at(bytes, eocd + 10)? as usize;
    let dir_size = u32_at(bytes, eocd + 12)? as usize;
    let dir_start = u32_at(bytes, eocd + 16)? as usize;
    if count == 0xFFFF || dir_start == 0xFFFF_FFFF || dir_size == 0xFFFF_FFFF {
        return Err("ZIP64 archives are not supported".into());
    }
    if dir_start
        .checked_add(dir_size)
        .is_none_or(|end| end > bytes.len())
    {
        return Err("truncated zip".into());
    }
    let mut budget = Budget::new(limits);
    let mut out = Vec::new();
    let mut at = dir_start;
    for _ in 0..count {
        if u32_at(bytes, at)? != 0x0201_4b50 {
            return Err("corrupt zip central directory".into());
        }
        budget.entry()?;
        let flags = u16_at(bytes, at + 8)?;
        let method = u16_at(bytes, at + 10)?;
        let compressed = u32_at(bytes, at + 20)? as usize;
        let name_len = u16_at(bytes, at + 28)? as usize;
        let extra_len = u16_at(bytes, at + 30)? as usize;
        let comment_len = u16_at(bytes, at + 32)? as usize;
        let external = u32_at(bytes, at + 38)?;
        let local = u32_at(bytes, at + 42)? as usize;
        let raw_name = bytes
            .get(at + 46..at + 46 + name_len)
            .ok_or("truncated zip")?;
        let raw_name = String::from_utf8_lossy(raw_name).to_string();
        at += 46 + name_len + extra_len + comment_len;

        let mode = external >> 16;
        let file_type = mode & 0o170_000;
        if raw_name.ends_with('/') || file_type == 0o040_000 {
            clean_path(&raw_name)?;
            continue;
        }
        let path = clean_path(&raw_name)?;
        if file_type != 0 && file_type != 0o100_000 {
            return Err(format!("{path}: links and special files are not allowed"));
        }
        if flags & 1 != 0 {
            return Err(format!("{path}: encrypted entries are not supported"));
        }
        if compressed == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
            return Err("ZIP64 archives are not supported".into());
        }
        if u32_at(bytes, local)? != 0x0403_4b50 {
            return Err(format!("{path}: corrupt local header"));
        }
        let data_at =
            local + 30 + u16_at(bytes, local + 26)? as usize + u16_at(bytes, local + 28)? as usize;
        let data = data_at
            .checked_add(compressed)
            .and_then(|end| bytes.get(data_at..end))
            .ok_or_else(|| format!("{path}: truncated entry"))?;
        let content = match method {
            0 => budget.take(&path, data)?,
            8 => budget.take(&path, DeflateDecoder::new(data))?,
            other => return Err(format!("{path}: unsupported compression method {other}")),
        };
        out.push(Entry {
            path,
            bytes: content,
            executable: mode & 0o111 != 0,
        });
    }
    Ok(out)
}

fn octal(field: &[u8]) -> Result<u64, String> {
    let text: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| format!("corrupt tar header field {text:?}"))
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).to_string()
}

/// The `path` record of a pax extended header, if any.
fn pax_path(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);
    text.lines().find_map(|line| {
        let (_, record) = line.split_once(' ')?;
        record.strip_prefix("path=").map(str::to_string)
    })
}

fn read_tar(bytes: &[u8], limits: Limits) -> Result<Vec<Entry>, String> {
    let mut budget = Budget::new(limits);
    let mut out = Vec::new();
    let mut at = 0usize;
    let mut long_name: Option<String> = None;
    while at + 512 <= bytes.len() {
        let header = &bytes[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        budget.entry()?;
        let size = octal(&header[124..136])?;
        let kind = header[156];
        let data_at = at + 512;
        let size_usize = usize::try_from(size).map_err(|_| "corrupt tar entry size".to_string())?;
        let data_end = data_at
            .checked_add(size_usize)
            .filter(|end| *end <= bytes.len())
            .ok_or("truncated tar archive")?;
        let data = &bytes[data_at..data_end];
        at = data_at + size_usize.div_ceil(512) * 512;

        let mut name = cstr(&header[0..100]);
        if &header[257..262] == b"ustar" {
            let prefix = cstr(&header[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        if let Some(long) = long_name.take() {
            name = long;
        }
        match kind {
            // GNU long name and pax headers describe the next entry.
            b'L' => {
                long_name = Some(cstr(data));
                continue;
            }
            b'x' => {
                long_name = pax_path(data);
                continue;
            }
            b'g' => continue,
            b'5' => {
                clean_path(&name)?;
                continue;
            }
            b'0' | 0 | b'7' => {}
            _ => {
                return Err(format!(
                    "{}: links and special files are not allowed",
                    clean_path(&name).unwrap_or(name)
                ));
            }
        }
        let path = clean_path(&name)?;
        if size > limits.max_file {
            return Err(format!(
                "{path} is larger than {} KiB",
                limits.max_file / 1024
            ));
        }
        let mode = octal(&header[100..108]).unwrap_or(0o644);
        let content = budget.take(&path, data)?;
        out.push(Entry {
            path,
            bytes: content,
            executable: mode & 0o111 != 0,
        });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ustar archive: (path, bytes, type flag, mode).
    pub fn tar(entries: &[(&str, &[u8], u8, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, bytes, kind, mode) in entries {
            let mut header = [0u8; 512];
            header[..path.len()].copy_from_slice(path.as_bytes());
            header[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
            header[124..135].copy_from_slice(format!("{:011o}", bytes.len()).as_bytes());
            header[156] = *kind;
            header[257..263].copy_from_slice(b"ustar\0");
            header[148..156].copy_from_slice(b"        ");
            let sum: u32 = header.iter().map(|b| *b as u32).sum();
            header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend_from_slice(&header);
            out.extend_from_slice(bytes);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    /// A zip archive, deflated: (path, bytes, unix mode).
    pub fn zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        use flate2::{Compression, write::DeflateEncoder};
        use std::io::Write;
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (path, bytes, mode) in entries {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(bytes).unwrap();
            let data = enc.finish().unwrap();
            let offset = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes()); // crc (not checked)
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&(path.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(path.as_bytes());
            out.extend_from_slice(&data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&[20, 3, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            central.extend_from_slice(&(path.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&(mode << 16).to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(path.as_bytes());
        }
        let dir_start = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&dir_start.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn gz(bytes: &[u8]) -> Vec<u8> {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn zip_and_tar_round_trip_with_modes() {
        let z = zip(&[
            ("skill/SKILL.md", b"---\nname: x\n---\nbody", 0o100644),
            ("skill/scripts/run.sh", b"echo hi", 0o100755),
        ]);
        assert_eq!(Kind::sniff(&z), Some(Kind::Zip));
        let entries = read(Kind::Zip, &z, Limits::default()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "skill/SKILL.md");
        assert!(!entries[0].executable);
        assert!(entries[1].executable);

        let t = gz(&tar(&[
            ("skill/", b"", b'5', 0o755),
            ("skill/SKILL.md", b"hello", b'0', 0o644),
        ]));
        assert_eq!(Kind::sniff(&t), Some(Kind::TarGz));
        let entries = read(Kind::TarGz, &t, Limits::default()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].bytes, b"hello");
    }

    #[test]
    fn traversal_and_absolute_paths_are_refused() {
        for bad in [
            "../evil",
            "a/../../evil",
            "/etc/passwd",
            "C:/x",
            "a\\..\\..\\b",
        ] {
            let z = zip(&[(bad, b"x", 0o100644)]);
            assert!(read(Kind::Zip, &z, Limits::default()).is_err(), "{bad}");
            let t = tar(&[(bad, b"x", b'0', 0o644)]);
            assert!(read(Kind::Tar, &t, Limits::default()).is_err(), "{bad}");
        }
        assert_eq!(clean_path("./a//b/./c").unwrap(), "a/b/c");
    }

    #[test]
    fn links_are_refused() {
        let t = tar(&[("skill/link", b"", b'2', 0o777)]);
        assert!(
            read(Kind::Tar, &t, Limits::default())
                .unwrap_err()
                .contains("links")
        );
        let t = tar(&[("skill/hard", b"", b'1', 0o644)]);
        assert!(read(Kind::Tar, &t, Limits::default()).is_err());
        let z = zip(&[("skill/link", b"/etc/passwd", 0o120777)]);
        assert!(
            read(Kind::Zip, &z, Limits::default())
                .unwrap_err()
                .contains("links")
        );
    }

    #[test]
    fn size_bombs_stop_at_the_limits() {
        let zeros = vec![0u8; 3 * 1024 * 1024];
        let z = zip(&[("skill/big.txt", &zeros, 0o100644)]);
        assert!(z.len() < 64 * 1024, "compresses well: {}", z.len());
        let err = read(Kind::Zip, &z, Limits::default()).unwrap_err();
        assert!(err.contains("larger than"), "{err}");

        let limits = Limits {
            max_entries: 1000,
            max_file: 1024 * 1024,
            max_total: 2 * 1024 * 1024,
        };
        let mb = vec![b'a'; 1024 * 1024];
        let many: Vec<(String, &[u8], u32)> = (0..3)
            .map(|i| (format!("skill/f{i}.txt"), mb.as_slice(), 0o100644))
            .collect();
        let refs: Vec<(&str, &[u8], u32)> =
            many.iter().map(|(p, b, m)| (p.as_str(), *b, *m)).collect();
        let err = read(Kind::Zip, &zip(&refs), limits).unwrap_err();
        assert!(err.contains("unpacks to more than"), "{err}");

        let gzipped = gz(&tar(&[("skill/big", &zeros, b'0', 0o644)]));
        assert!(read(Kind::TarGz, &gzipped, Limits::default()).is_err());

        let lots: Vec<(String, &[u8], u32)> = (0..1001)
            .map(|i| (format!("s/{i}"), b"x".as_slice(), 0o100644))
            .collect();
        let refs: Vec<(&str, &[u8], u32)> =
            lots.iter().map(|(p, b, m)| (p.as_str(), *b, *m)).collect();
        assert!(
            read(Kind::Zip, &zip(&refs), Limits::default())
                .unwrap_err()
                .contains("entries")
        );
    }

    #[test]
    fn kinds_come_from_names() {
        assert_eq!(Kind::of("https://x/a.zip?dl=1"), Some(Kind::Zip));
        assert_eq!(Kind::of("a.TGZ"), Some(Kind::TarGz));
        assert_eq!(Kind::of("a.tar.gz#skill"), Some(Kind::TarGz));
        assert_eq!(Kind::of("a.tar"), Some(Kind::Tar));
        assert_eq!(Kind::of("SKILL.md"), None);
    }
}
