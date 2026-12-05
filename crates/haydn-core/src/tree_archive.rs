//! A tree as the tar archive of exactly what Git stores, for a runtime that
//! takes the tree as a stream. No file system on the host holds it, so no
//! host rule about letter case or Unicode normalization can fold two names
//! together; the runtime unpacks it where its own file system decides.
//!
//! Directories come first, then each file, then each link with the target
//! Git records, as [`RepositoryView::materialize`] places them.

use crate::Result;
use crate::repository::{EntryKind, RepositoryView};

/// The largest file a tree may carry into a runner.
const FILE_LIMIT: usize = 16 * 1024 * 1024;
/// The most a tree may hold in all.
const TREE_LIMIT: usize = 128 * 1024 * 1024;
const BLOCK: usize = 512;

/// The archive of `tree`.
pub fn tar(repository: &dyn RepositoryView, tree: &str) -> Result<Vec<u8>> {
    let mut archive = Archive::default();
    let mut total = 0;
    let mut links = Vec::new();
    for entry in repository.entries(tree)? {
        match entry.kind {
            EntryKind::Symlink => links.push(entry),
            EntryKind::File | EntryKind::Executable => {
                let data = repository.blob(&entry.object, FILE_LIMIT)?;
                total += data.len();
                if total > TREE_LIMIT {
                    return Err("snapshot exceeds 128 MiB".into());
                }
                archive.file(&entry.path, entry.kind == EntryKind::Executable, &data);
            }
            EntryKind::Other => {
                return Err(format!("unsupported snapshot entry {}", entry.path).into());
            }
        }
    }
    for entry in links {
        let target = repository.blob(&entry.object, FILE_LIMIT)?;
        total += target.len();
        if total > TREE_LIMIT {
            return Err("snapshot exceeds 128 MiB".into());
        }
        archive.link(&entry.path, &target);
    }
    Ok(archive.finish())
}

/// A tar archive being written, entry by entry.
#[derive(Default)]
struct Archive {
    bytes: Vec<u8>,
    directories: std::collections::BTreeSet<String>,
}

impl Archive {
    fn file(&mut self, path: &str, executable: bool, data: &[u8]) {
        self.parents(path);
        let mode = if executable { 0o755 } else { 0o644 };
        self.entry(path.as_bytes(), mode, b'0', b"", data);
    }

    fn link(&mut self, path: &str, target: &[u8]) {
        self.parents(path);
        self.entry(path.as_bytes(), 0o777, b'2', target, b"");
    }

    /// A directory entry for each parent of `path` not yet written, outermost first.
    fn parents(&mut self, path: &str) {
        let mut end = 0;
        while let Some(slash) = path[end..].find('/') {
            end += slash;
            let directory = &path[..end];
            end += 1;
            if self.directories.insert(directory.to_owned()) {
                let name = format!("{directory}/");
                self.entry(name.as_bytes(), 0o755, b'5', b"", b"");
            }
        }
    }

    fn entry(&mut self, name: &[u8], mode: u32, kind: u8, link: &[u8], data: &[u8]) {
        if name.len() > 100 || link.len() > 100 {
            let mut records = Vec::new();
            if name.len() > 100 {
                records.extend(record("path", name));
            }
            if link.len() > 100 {
                records.extend(record("linkpath", link));
            }
            self.header(b"PaxHeader", 0o644, b'x', b"", records.len());
            self.pad(&records);
        }
        self.header(name, mode, kind, link, data.len());
        self.pad(data);
    }

    fn pad(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
        self.bytes
            .resize(self.bytes.len().next_multiple_of(BLOCK), 0);
    }

    fn header(&mut self, name: &[u8], mode: u32, kind: u8, link: &[u8], size: usize) {
        let mut block = [0_u8; BLOCK];
        let put = |block: &mut [u8; BLOCK], at: usize, width: usize, bytes: &[u8]| {
            let length = bytes.len().min(width);
            block[at..at + length].copy_from_slice(&bytes[..length]);
        };
        put(&mut block, 0, 100, name);
        put(&mut block, 100, 8, format!("{mode:07o}\0").as_bytes());
        put(&mut block, 108, 8, b"0000000\0");
        put(&mut block, 116, 8, b"0000000\0");
        put(&mut block, 124, 12, format!("{size:011o}\0").as_bytes());
        put(&mut block, 136, 12, b"00000000000\0");
        block[148..156].fill(b' ');
        block[156] = kind;
        put(&mut block, 157, 100, link);
        put(&mut block, 257, 8, b"ustar\x0000");
        let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
        put(&mut block, 148, 8, format!("{sum:06o}\0 ").as_bytes());
        self.bytes.extend_from_slice(&block);
    }

    fn finish(mut self) -> Vec<u8> {
        self.bytes.resize(self.bytes.len() + 2 * BLOCK, 0);
        self.bytes
    }
}

/// One pax record, `LENGTH KEY=VALUE\n`, whose length counts itself.
fn record(key: &str, value: &[u8]) -> Vec<u8> {
    let body = key.len() + value.len() + 3;
    let mut length = body + 1;
    while length.to_string().len() + body != length {
        length = length.to_string().len() + body;
    }
    let mut record = format!("{length} {key}=").into_bytes();
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entries of an archive: type flag, name and data.
    fn read(bytes: &[u8]) -> Vec<(u8, String, Vec<u8>)> {
        let mut entries = Vec::new();
        let mut at = 0;
        let mut pax: Option<Vec<u8>> = None;
        while bytes[at..at + BLOCK].iter().any(|byte| *byte != 0) {
            let block = &bytes[at..at + BLOCK];
            let text = |from: usize, to: usize| {
                let field = &block[from..to];
                let end = field
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(field.len());
                String::from_utf8_lossy(&field[..end]).into_owned()
            };
            let size = usize::from_str_radix(text(124, 135).trim(), 8).unwrap();
            let checksum = u32::from_str_radix(text(148, 154).trim(), 8).unwrap();
            let mut summed = block.to_vec();
            summed[148..156].fill(b' ');
            assert_eq!(checksum, summed.iter().map(|b| u32::from(*b)).sum::<u32>());
            let data = bytes[at + BLOCK..at + BLOCK + size].to_vec();
            at += BLOCK + size.next_multiple_of(BLOCK);
            if block[156] == b'x' {
                pax = Some(data);
                continue;
            }
            let mut name = text(0, 100);
            if let Some(records) = pax.take() {
                let records = String::from_utf8(records).unwrap();
                name = records
                    .split_once(" path=")
                    .unwrap()
                    .1
                    .trim_end()
                    .to_owned();
            }
            entries.push((block[156], name, data));
        }
        entries
    }

    #[test]
    fn each_name_is_kept_as_written_and_parents_come_first() {
        let mut archive = Archive::default();
        archive.file("a/b/Zu\u{308}rich.svg", false, b"nfd");
        archive.file("a/b/Z\u{fc}rich.svg", true, b"nfc");
        archive.link("a/link", "b/Z\u{fc}rich.svg".as_bytes());
        let entries = read(&archive.finish());
        let names: Vec<_> = entries.iter().map(|(_, name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "a/",
                "a/b/",
                "a/b/Zu\u{308}rich.svg",
                "a/b/Z\u{fc}rich.svg",
                "a/link"
            ]
        );
        assert_eq!(
            entries.iter().map(|(kind, ..)| *kind).collect::<Vec<_>>(),
            [b'5', b'5', b'0', b'0', b'2']
        );
        assert_eq!(entries[2].2, b"nfd");
        assert_eq!(entries[3].2, b"nfc");
    }

    #[test]
    fn a_name_longer_than_a_header_holds_goes_in_a_pax_record() {
        let long = format!("{}/file.txt", "d".repeat(120));
        let mut archive = Archive::default();
        archive.file(&long, false, b"x");
        let entries = read(&archive.finish());
        assert_eq!(entries.last().unwrap().1, long);
    }

    #[test]
    fn a_record_counts_its_own_length() {
        for value in ["x", &"y".repeat(90), &"z".repeat(95)] {
            let text = record("path", value.as_bytes());
            let digits = text.iter().position(|byte| *byte == b' ').unwrap();
            let length: usize = String::from_utf8_lossy(&text[..digits]).parse().unwrap();
            assert_eq!(length, text.len());
        }
    }

    #[test]
    fn the_archive_ends_with_two_empty_blocks() {
        let bytes = Archive::default().finish();
        assert_eq!(bytes, vec![0; 2 * BLOCK]);
    }
}
