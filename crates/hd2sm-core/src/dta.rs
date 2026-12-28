//! Reading one file out of a `.dta` archive, as OpenHD2 packs its mods (`docs/02-plan.md` §8.6).
//!
//! Only what the archives of its `Mods` folder can be: packed without a key, in the format `ISD0` or `ISD1`,
//! their files in blocks of 32 KB that are stored, LZSS or LZ4. An archive packed with a key is told by its
//! checksums; its files are not read. The format is described in OpenHD2's `rw_data/docs`.
//!
//! Archives come from mods, so nothing in one is trusted: every offset and size is checked, a file is at
//! most as large as the caller allows, and a damaged one is an error, never a guess.

use std::io::{self, Read, Seek, SeekFrom};

/// What a block decodes to, but for the last one.
const BLOCK_SIZE: usize = 0x8000;
/// One entry of the table of files.
const ENTRY_SIZE: usize = 0x1C;
/// The table of an archive with half a million files.
const TABLE_MAX: u64 = 16 * 1024 * 1024;
const HEADER_SIZE: usize = 0x20;
/// The characters of a name's end that the table has.
const TAIL_SIZE: usize = 16;
const CHECKSUM_SEED: u16 = 0xFF;

#[derive(Debug, thiserror::Error)]
pub enum DtaError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("it is not a .dta archive")]
    NotAnArchive,
    #[error("it is packed with a key, or damaged")]
    Keyed,
    #[error("the file in it is damaged")]
    Damaged,
    #[error("the file in it is larger than {max} bytes")]
    TooLarge { max: usize },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Version {
    Isd0,
    Isd1,
}

/// The file `name` (its folders between `\` or `/`, in any case) of an archive, or `None` when the archive
/// has no such file.
pub fn read_file<R: Read + Seek>(
    archive: &mut R,
    name: &str,
    max: usize,
) -> Result<Option<Vec<u8>>, DtaError> {
    let name = name.replace('/', "\\").to_ascii_uppercase().into_bytes();
    let (version, table) = read_table(archive)?;
    let hash = name_hash(&name);
    let mut tail = [0u8; TAIL_SIZE];
    let end = &name[name.len().saturating_sub(TAIL_SIZE)..];
    tail[..end.len()].copy_from_slice(end);
    for entry in table.as_chunks::<ENTRY_SIZE>().0 {
        if u32_at(entry, 0) != hash || entry[0x0C..] != tail {
            continue;
        }
        archive.seek(SeekFrom::Start(u64::from(u32_at(entry, 4))))?;
        let mut header = [0u8; HEADER_SIZE];
        exact(archive, &mut header)?;
        let name_field = match version {
            Version::Isd0 => u16_at(&header, 0x18),
            Version::Isd1 => u16_at(&header, 0x1C),
        };
        let mut found = vec![0u8; usize::from(name_field & 0x7FFF)];
        exact(archive, &mut found)?;
        if !found.eq_ignore_ascii_case(&name) {
            continue;
        }
        let size = u32_at(&header, 0x10) as usize;
        if size > max {
            return Err(DtaError::TooLarge { max });
        }
        if u32_at(&header, 0x14) as usize != size.div_ceil(BLOCK_SIZE) {
            return Err(DtaError::Damaged);
        }
        let blocks = u64::from(u32_at(entry, 8));
        return match version {
            Version::Isd0 => read_isd0(archive, blocks, size),
            Version::Isd1 => read_isd1(archive, blocks, size, &header, &found),
        }
        .map(Some);
    }
    Ok(None)
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Fills `buffer`; an archive that ends before is damaged.
fn exact(archive: &mut impl Read, buffer: &mut [u8]) -> Result<(), DtaError> {
    archive.read_exact(buffer).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            DtaError::Damaged
        } else {
            DtaError::Io(error)
        }
    })
}

fn checksum(bytes: &[u8], seed: u16) -> u16 {
    bytes.iter().fold(seed, |sum, &byte| {
        sum.wrapping_add(u16::from(byte)) ^ u16::from(!byte)
    })
}

/// The length of the upper-case name and the sum of its characters.
fn name_hash(name: &[u8]) -> u32 {
    let sum = name
        .iter()
        .fold(0u16, |sum, &byte| sum.wrapping_add(u16::from(byte)));
    ((name.len() as u32) << 16) | u32::from(sum)
}

fn read_table<R: Read + Seek>(archive: &mut R) -> Result<(Version, Vec<u8>), DtaError> {
    let length = archive.seek(SeekFrom::End(0))?;
    archive.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 0x18];
    let size = header.len().min(length as usize);
    exact(archive, &mut header[..size])?;
    let version = match &header[..4] {
        b"ISD0" if size >= 0x14 => Version::Isd0,
        b"ISD1" if size == 0x18 => Version::Isd1,
        _ => return Err(DtaError::NotAnArchive),
    };
    let (at, table_size) = (
        u64::from(u32_at(&header, 0x08)),
        u64::from(u32_at(&header, 0x0C)),
    );
    let end = at + table_size;
    let right = match version {
        Version::Isd0 => end <= length,
        Version::Isd1 => {
            let wanted = u32_at(&header, 0x14);
            header[0x14..].fill(0);
            end == length && u32::from(checksum(&header, CHECKSUM_SEED)) == wanted
        }
    };
    if !right || table_size > TABLE_MAX {
        return Err(DtaError::Keyed);
    }
    archive.seek(SeekFrom::Start(at))?;
    let mut table = vec![0u8; table_size as usize];
    exact(archive, &mut table)?;
    if version == Version::Isd1
        && u32::from(checksum(&table, CHECKSUM_SEED)) != u32_at(&header, 0x10)
    {
        return Err(DtaError::Keyed);
    }
    Ok((version, table))
}

/// How much block `number` of a file of `size` bytes decodes to.
fn block_length(size: usize, number: usize) -> usize {
    (size - number * BLOCK_SIZE).min(BLOCK_SIZE)
}

/// The blocks one after the other, each with its stored size and its type in front.
fn read_isd0<R: Read + Seek>(archive: &mut R, at: u64, size: usize) -> Result<Vec<u8>, DtaError> {
    archive.seek(SeekFrom::Start(at))?;
    let mut content = Vec::with_capacity(size);
    for number in 0..size.div_ceil(BLOCK_SIZE) {
        let mut sizes = [0u8; 4];
        exact(archive, &mut sizes)?;
        let mut block = vec![0u8; usize::from(u16_at(&sizes, 0))];
        exact(archive, &mut block)?;
        let (kind, data) = block.split_first().ok_or(DtaError::Damaged)?;
        decode(*kind, data, block_length(size, number), &mut content)?;
    }
    Ok(content)
}

/// The sizes, checksums and types of all blocks follow the name; the blocks have only their data.
fn read_isd1<R: Read + Seek>(
    archive: &mut R,
    at: u64,
    size: usize,
    header: &[u8; HEADER_SIZE],
    name: &[u8],
) -> Result<Vec<u8>, DtaError> {
    let mut plain = *header;
    plain[0x18..0x1C].fill(0);
    if u32::from(checksum(&plain, CHECKSUM_SEED)) != u32_at(header, 0x18) {
        return Err(DtaError::Damaged);
    }
    let count = size.div_ceil(BLOCK_SIZE);
    let mut sizes = vec![0u8; count * 4];
    exact(archive, &mut sizes)?;
    let mut kinds = vec![0u8; count];
    exact(archive, &mut kinds)?;
    let sum = checksum(name, CHECKSUM_SEED);
    if checksum(&kinds, checksum(&sizes, sum)) != u16_at(header, 0x1E) {
        return Err(DtaError::Damaged);
    }
    archive.seek(SeekFrom::Start(at))?;
    let mut content = Vec::with_capacity(size);
    for (number, (sizes, kind)) in sizes.as_chunks::<4>().0.iter().zip(kinds).enumerate() {
        let mut data = vec![0u8; usize::from(u16_at(sizes, 0))];
        exact(archive, &mut data)?;
        if checksum(&data, CHECKSUM_SEED) != u16_at(sizes, 2) {
            return Err(DtaError::Damaged);
        }
        decode(kind, &data, block_length(size, number), &mut content)?;
    }
    Ok(content)
}

/// Appends a block, which has to give `length` bytes.
fn decode(kind: u8, data: &[u8], length: usize, content: &mut Vec<u8>) -> Result<(), DtaError> {
    let block = match kind {
        1 => lzss(data, length),
        2 => lz4(data, length),
        // (8 and up are compressed sounds, which no text is.)
        0 | 3..=7 => Some(data.to_vec()),
        _ => None,
    };
    match block {
        Some(block) if block.len() == length => {
            content.extend_from_slice(&block);
            Ok(())
        }
        _ => Err(DtaError::Damaged),
    }
}

/// Appends `length` bytes from `distance` back, one by one: they may be ones just appended.
fn copy_back(out: &mut Vec<u8>, distance: usize, length: usize) -> Option<()> {
    let from = out.len().checked_sub(distance)?;
    for at in from..from + length {
        out.push(*out.get(at)?);
    }
    Some(())
}

/// Groups of 16 items, each group after 16 flags: a byte as it is, a copy from before, or one byte many
/// times. `None` for what is not that, or more than `max` bytes.
fn lzss(data: &[u8], max: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(max);
    let mut rest = data.iter().copied();
    while let Some(high) = rest.next() {
        let mut flags = u16::from_be_bytes([high, rest.next()?]);
        for _ in 0..16 {
            let Some(first) = rest.next() else { break };
            if flags & 0x8000 == 0 {
                out.push(first);
            } else {
                let second = rest.next()?;
                let distance = usize::from(first) << 4 | usize::from(second >> 4);
                let low = usize::from(second & 0xF);
                if distance == 0 {
                    let length = (low << 8 | usize::from(rest.next()?)) + 16;
                    out.resize(out.len() + length, rest.next()?);
                } else {
                    copy_back(&mut out, distance, low + 3)?;
                }
            }
            if out.len() > max {
                return None;
            }
            flags <<= 1;
        }
    }
    Some(out)
}

/// One LZ4 block. `None` for what is not one, or more than `max` bytes.
fn lz4(data: &[u8], max: usize) -> Option<Vec<u8>> {
    /// A length of 15 goes on in the bytes after it, up to the first below 255.
    fn length(first: u8, rest: &mut &[u8]) -> Option<usize> {
        let mut length = usize::from(first);
        let mut more = if first == 15 { 255 } else { 0 };
        while more == 255 {
            (more, *rest) = rest.split_first().map(|(&more, after)| (more, after))?;
            length += usize::from(more);
        }
        Some(length)
    }
    let mut out = Vec::with_capacity(max);
    let mut rest = data;
    while let Some((&token, after)) = rest.split_first() {
        rest = after;
        let literals = length(token >> 4, &mut rest)?;
        let (plain, after) = rest.split_at_checked(literals)?;
        out.extend_from_slice(plain);
        rest = after;
        // (The last sequence has no copy.)
        if !rest.is_empty() {
            let (distance, after) = rest.split_at_checked(2)?;
            rest = after;
            let distance = usize::from(u16_at(distance, 0));
            let copied = length(token & 0xF, &mut rest)? + 4;
            if distance == 0 || out.len() + copied > max {
                return None;
            }
            copy_back(&mut out, distance, copied)?;
        }
        if out.len() > max {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const NAME: &str = "Tables/OpenHD2/maps.toml";
    const MAX: usize = 1024 * 1024;

    /// One block of a file: its type, its data, and how much it decodes to.
    struct Block {
        kind: u8,
        data: Vec<u8>,
        length: usize,
    }

    fn stored(data: &[u8]) -> Vec<Block> {
        data.chunks(BLOCK_SIZE)
            .map(|part| Block {
                kind: 0,
                data: part.to_vec(),
                length: part.len(),
            })
            .collect()
    }

    fn header_of(blocks: &[Block], name_at: usize, name: &str) -> [u8; HEADER_SIZE] {
        let mut header = [0u8; HEADER_SIZE];
        let size: usize = blocks.iter().map(|b| b.length).sum();
        header[0x10..0x14].copy_from_slice(&(size as u32).to_le_bytes());
        header[0x14..0x18].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
        header[name_at..name_at + 2].copy_from_slice(&(name.len() as u16).to_le_bytes());
        header
    }

    fn entry(name: &str, header_at: usize, data_at: usize) -> Vec<u8> {
        let mut entry = Vec::new();
        entry.extend(name_hash(name.as_bytes()).to_le_bytes());
        entry.extend((header_at as u32).to_le_bytes());
        entry.extend((data_at as u32).to_le_bytes());
        let mut tail = [0u8; TAIL_SIZE];
        let end = &name.as_bytes()[name.len().saturating_sub(TAIL_SIZE)..];
        tail[..end.len()].copy_from_slice(end);
        entry.extend(tail);
        entry
    }

    fn isd1(files: &[(&str, Vec<Block>)]) -> Vec<u8> {
        let mut archive = vec![0u8; 0x18];
        let mut table = Vec::new();
        for (name, blocks) in files {
            let name = name.replace('/', "\\").to_uppercase();
            let mut header = header_of(blocks, 0x1C, &name);
            let mut tables = Vec::new();
            for block in blocks {
                tables.extend((block.data.len() as u16).to_le_bytes());
                tables.extend(checksum(&block.data, CHECKSUM_SEED).to_le_bytes());
            }
            tables.extend(blocks.iter().map(|b| b.kind));
            let sum = checksum(&tables, checksum(name.as_bytes(), CHECKSUM_SEED));
            header[0x1E..].copy_from_slice(&sum.to_le_bytes());
            let sum = u32::from(checksum(&header, CHECKSUM_SEED));
            header[0x18..0x1C].copy_from_slice(&sum.to_le_bytes());
            let at = archive.len();
            archive.extend(header);
            archive.extend(name.as_bytes());
            archive.extend(tables);
            table.extend(entry(&name, at, archive.len()));
            archive.extend(blocks.iter().flat_map(|b| b.data.iter()));
        }
        let mut header = b"ISD1".to_vec();
        header.extend([0; 4]);
        header.extend((archive.len() as u32).to_le_bytes());
        header.extend((table.len() as u32).to_le_bytes());
        header.extend(u32::from(checksum(&table, CHECKSUM_SEED)).to_le_bytes());
        header.extend([0; 4]);
        let sum = u32::from(checksum(&header, CHECKSUM_SEED));
        header[0x14..].copy_from_slice(&sum.to_le_bytes());
        archive[..0x18].copy_from_slice(&header);
        archive.extend(table);
        archive
    }

    fn isd0(name: &str, blocks: &[Block]) -> Vec<u8> {
        let name = name.replace('/', "\\").to_uppercase();
        let mut archive = vec![0u8; 0x14];
        archive.extend(header_of(blocks, 0x18, &name));
        archive.extend(name.as_bytes());
        let table = entry(&name, 0x14, archive.len());
        for block in blocks {
            archive.extend((block.data.len() as u32 + 1).to_le_bytes());
            archive.push(block.kind);
            archive.extend(&block.data);
        }
        let mut header = b"ISD0".to_vec();
        header.extend([0; 4]);
        header.extend((archive.len() as u32).to_le_bytes());
        header.extend((table.len() as u32).to_le_bytes());
        header.extend([0; 4]);
        archive[..0x14].copy_from_slice(&header);
        archive.extend(table);
        archive
    }

    fn read(archive: &[u8], name: &str) -> Result<Option<Vec<u8>>, DtaError> {
        read_file(&mut Cursor::new(archive), name, MAX)
    }

    #[test]
    fn finds_the_file_whatever_its_case_and_says_when_there_is_none() {
        let long = "[every_map.items]\n600 = 1\n".repeat(4000);
        let archive = isd1(&[
            ("Tables/OpenHD2/items.toml", stored(b"other")),
            (NAME, stored(long.as_bytes())),
        ]);
        for name in [NAME, r"tables\openhd2\MAPS.TOML"] {
            assert_eq!(read(&archive, name).unwrap().unwrap(), long.as_bytes());
        }
        assert!(
            read(&archive, "Tables/OpenHD2/shots.toml")
                .unwrap()
                .is_none()
        );
        // The same length, sum and last characters: only the whole name tells them apart.
        assert!(
            read(&archive, "balTes/OpenHD2/maps.toml")
                .unwrap()
                .is_none()
        );
        assert!(read(&isd1(&[]), NAME).unwrap().is_none());
        assert_eq!(
            read(&isd0(NAME, &stored(long.as_bytes())), NAME)
                .unwrap()
                .unwrap(),
            long.as_bytes()
        );
        assert_eq!(read(&isd1(&[(NAME, vec![])]), NAME).unwrap().unwrap(), b"");
    }

    #[test]
    fn decodes_both_compressions() {
        // Eight plain bytes, 6 from 8 back, 18 times 'z'.
        let mut packed = vec![0b0000_0000, 0b1100_0000];
        packed.extend(b"deathmat");
        packed.extend([0x00, 0x83, 0x00, 0x00, 0x02, b'z']);
        let wanted = [&b"deathmatdeathm"[..], &[b'z'; 18]].concat();
        assert_eq!(lzss(&packed, 32).unwrap(), wanted);
        let blocks = || {
            vec![Block {
                kind: 1,
                data: packed.clone(),
                length: 32,
            }]
        };
        assert_eq!(
            read(&isd1(&[(NAME, blocks())]), NAME).unwrap().unwrap(),
            wanted
        );
        assert_eq!(read(&isd0(NAME, &blocks()), NAME).unwrap().unwrap(), wanted);

        // "ab", then 2 back 15 + 255 + 1 + 4 times, then "end".
        let packed = [0x2F, b'a', b'b', 2, 0, 255, 1, 0x30, b'e', b'n', b'd'];
        let mut wanted: Vec<u8> = b"ab".iter().copied().cycle().take(2 + 275).collect();
        wanted.extend(b"end");
        assert_eq!(lz4(&packed, 1000).unwrap(), wanted);
        let block = Block {
            kind: 2,
            data: packed.to_vec(),
            length: wanted.len(),
        };
        assert_eq!(
            read(&isd1(&[(NAME, vec![block])]), NAME).unwrap().unwrap(),
            wanted
        );
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        let good = isd1(&[(NAME, stored(b"[deathmatch]"))]);
        for not in [
            &b""[..],
            b"ISD",
            b"ISD1",
            b"PK\x03\x04 a zip file, by its name",
        ] {
            assert!(matches!(read(not, NAME), Err(DtaError::NotAnArchive)));
        }
        // A key turns the header's numbers into others.
        let mut keyed = good.clone();
        keyed[4..0x18].iter_mut().for_each(|byte| *byte ^= 0x5A);
        assert!(matches!(read(&keyed, NAME), Err(DtaError::Keyed)));
        let mut cut = good.clone();
        cut.pop();
        assert!(matches!(read(&cut, NAME), Err(DtaError::Keyed)));
        // One byte of the text changed.
        let mut changed = good.clone();
        let at = changed.windows(5).position(|w| w == b"death").unwrap();
        changed[at] = b'x';
        assert!(matches!(read(&changed, NAME), Err(DtaError::Damaged)));
        let huge = isd1(&[(NAME, stored(&vec![b' '; MAX + 1]))]);
        assert!(matches!(
            read(&huge, NAME),
            Err(DtaError::TooLarge { max: MAX })
        ));
        // Copies from before the beginning, lengths past the end, more than there is room for.
        assert_eq!(lzss(&[0x80, 0, 0x00, 0x10], 10), None);
        assert_eq!(lzss(&[0x80, 0, 0x0F, 0xFF, 0xFF, b'x'], 10), None);
        assert_eq!(lz4(&[0x10, b'a', 2, 0], 10), None);
        assert_eq!(lz4(&[0xF0, 255], 10), None);
        assert_eq!(lz4(&[0x1F, b'a', 1, 0, 255, 0], 10), None);
        // A block that gives less than the file needs.
        let short = Block {
            kind: 0,
            data: b"abc".to_vec(),
            length: 4,
        };
        assert!(matches!(
            read(&isd1(&[(NAME, vec![short])]), NAME),
            Err(DtaError::Damaged)
        ));
    }
}
