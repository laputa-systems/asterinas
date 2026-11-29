// SPDX-License-Identifier: MPL-2.0

//! Bounded linear directory-entry editing for LC-20/21.
//!
//! Directory blocks are parsed into entries and rebuilt deterministically, so
//! adding or removing an entry never leaves a partially written record. Every
//! record length and name length is validated before use.

extern crate alloc;

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirError {
    Truncated,
    NameTooLong,
    NotFound,
    Exists,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawDirEntry {
    pub ino: u32,
    pub name: Vec<u8>,
    pub file_type: u8,
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

pub fn parse(data: &[u8]) -> Result<Vec<RawDirEntry>, DirError> {
    if data.iter().all(|byte| *byte == 0) {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    let mut cursor = 0usize;
    while cursor + 8 <= data.len() {
        let ino = u32::from_le_bytes(
            data[cursor..cursor + 4]
                .try_into()
                .map_err(|_| DirError::Truncated)?,
        );
        let rec_len = u16::from_le_bytes(
            data[cursor + 4..cursor + 6]
                .try_into()
                .map_err(|_| DirError::Truncated)?,
        ) as usize;
        let name_len = data[cursor + 6] as usize;
        let file_type = data[cursor + 7];
        if rec_len < 8 || cursor + rec_len > data.len() || name_len + 8 > rec_len {
            return Err(DirError::Truncated);
        }
        if ino != 0 {
            entries.push(RawDirEntry {
                ino,
                name: data[cursor + 8..cursor + 8 + name_len].to_vec(),
                file_type,
            });
        }
        cursor += rec_len;
    }
    Ok(entries)
}

fn build(entries: &[RawDirEntry], block_size: usize, minimum_len: usize) -> Result<Vec<u8>, DirError> {
    if block_size < 8 || block_size > u16::MAX as usize || minimum_len % block_size != 0 {
        return Err(DirError::Truncated);
    }
    let mut data = Vec::new();
    let mut last = None;
    for entry in entries {
        if entry.name.len() > 255 {
            return Err(DirError::NameTooLong);
        }
        let used = align4(8 + entry.name.len());
        if used > block_size {
            return Err(DirError::Truncated);
        }
        let remaining = block_size - data.len() % block_size;
        if remaining < used {
            let previous = last.ok_or(DirError::Truncated)?;
            let length = u16::try_from(data.len() + remaining - previous).map_err(|_| DirError::Truncated)?;
            data[previous + 4..previous + 6].copy_from_slice(&length.to_le_bytes());
            data.resize(data.len() + remaining, 0);
        }
        let start = data.len();
        data.extend_from_slice(&entry.ino.to_le_bytes());
        data.extend_from_slice(&(used as u16).to_le_bytes());
        data.push(entry.name.len() as u8);
        data.push(entry.file_type);
        data.extend_from_slice(&entry.name);
        data.resize(start + used, 0);
        last = Some(start);
    }
    if let Some(previous) = last {
        let remainder = data.len() % block_size;
        if remainder != 0 {
            let padding = block_size - remainder;
            let length = u16::try_from(data.len() + padding - previous).map_err(|_| DirError::Truncated)?;
            data[previous + 4..previous + 6].copy_from_slice(&length.to_le_bytes());
            data.resize(data.len() + padding, 0);
        }
    }
    while data.len() < minimum_len.max(block_size) {
        let start = data.len();
        data.resize(start + block_size, 0);
        data[start + 4..start + 6].copy_from_slice(&(block_size as u16).to_le_bytes());
    }
    Ok(data)
}

pub fn add(
    data: &[u8],
    ino: u32,
    name: &[u8],
    file_type: u8,
    block_size: usize,
) -> Result<Vec<u8>, DirError> {
    let mut entries = parse(data)?;
    if entries
        .iter()
        .any(|entry| entry.name == name)
    {
        return Err(DirError::Exists);
    }
    entries.push(RawDirEntry {
        ino,
        name: name.to_vec(),
        file_type,
    });
    build(&entries, block_size, data.len())
}

pub fn remove(data: &[u8], name: &[u8], block_size: usize) -> Result<Vec<u8>, DirError> {
    let mut entries = parse(data)?;
    let before = entries.len();
    entries.retain(|entry| entry.name != name);
    if entries.len() == before {
        return Err(DirError::NotFound);
    }
    build(&entries, block_size, data.len())
}

/// Changes one entry by name, preserving its inode and file type.
pub fn rename_entry(
    data: &[u8],
    old_name: &[u8],
    new_name: &[u8],
    block_size: usize,
) -> Result<Vec<u8>, DirError> {
    let mut entries = parse(data)?;
    if entries.iter().any(|entry| entry.name == new_name) {
        return Err(DirError::Exists);
    }
    let entry = entries
        .iter_mut()
        .find(|entry| entry.name == old_name)
        .ok_or(DirError::NotFound)?;
    entry.name = new_name.to_vec();
    build(&entries, block_size, data.len())
}

/// True when only the dot entries remain (an empty directory).
pub fn is_empty(data: &[u8]) -> Result<bool, DirError> {
    Ok(parse(data)?
        .iter()
        .all(|entry| entry.name == b"." || entry.name == b".."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_growth_preserves_block_boundaries_and_entries() {
        let block = 1024;
        let mut data = vec![0; block];
        for index in 0..100 {
            let name = alloc::format!("entry-{index:03}");
            data = add(&data, index + 11, name.as_bytes(), 1, block).unwrap();
        }
        assert!(data.len() > block);
        assert_eq!(data.len() % block, 0);
        for chunk in data.chunks_exact(block) {
            assert!(!parse(chunk).unwrap().is_empty());
        }
        assert_eq!(parse(&data).unwrap().len(), 100);
        for index in 0..75 {
            let name = alloc::format!("entry-{index:03}");
            data = remove(&data, name.as_bytes(), block).unwrap();
        }
        assert_eq!(data.len(), 2 * block);
        assert_eq!(parse(&data).unwrap().len(), 25);
        assert_eq!(parse(&data[block..]).unwrap().len(), 0);
    }

    #[test]
    fn add_and_remove_round_trip() {
        let block = 4096usize;
        let mut data = vec![0u8; block];
        data = add(&data, 2, b".", 2, block).unwrap();
        data = add(&data, 3, b"..", 2, block).unwrap();
        data = add(&data, 11, b"marker.txt", 1, block).unwrap();
        let entries = parse(&data).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].name, b"marker.txt");
        data = remove(&data, b"marker.txt", block).unwrap();
        assert_eq!(parse(&data).unwrap().len(), 2);
    }

    #[test]
    fn rename_and_empty_detection() {
        let block = 4096usize;
        let mut data = add(&vec![0u8; block], 2, b".", 2, block).unwrap();
        data = add(&data, 3, b"..", 2, block).unwrap();
        assert!(is_empty(&data).unwrap());
        data = add(&data, 11, b"a", 1, block).unwrap();
        assert!(!is_empty(&data).unwrap());
        data = rename_entry(&data, b"a", b"b", block).unwrap();
        let entries = parse(&data).unwrap();
        assert_eq!(entries[2].name, b"b");
        data = remove(&data, b"b", block).unwrap();
        assert!(is_empty(&data).unwrap());
    }

    #[test]
    fn renaming_an_alias_keeps_the_other_name() {
        let block = 4096;
        let data = add(&vec![0; block], 11, b"first", 1, block).unwrap();
        let data = add(&data, 11, b"second", 1, block).unwrap();
        let data = rename_entry(&data, b"second", b"third", block).unwrap();
        let entries = parse(&data).unwrap();
        assert_eq!(entries.iter().map(|entry| entry.name.as_slice()).collect::<Vec<_>>(), [b"first".as_slice(), b"third".as_slice()]);
    }

    #[test]
    fn rejects_duplicate_and_bad_records() {
        let block = 4096usize;
        let mut data = add(&vec![0u8; block], 11, b"a", 1, block).unwrap();
        assert_eq!(add(&data, 12, b"a", 1, block), Err(DirError::Exists));
        data[4] = 1;
        assert_eq!(parse(&data), Err(DirError::Truncated));
    }
}
