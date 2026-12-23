//! Pure-Rust IEEE 802.3 CRC-32 and PKZIP Store (method 0) archive writer.
//! Zero external dependencies; produces standard ZIP archives readable by
//! Windows Explorer, 7-Zip, and Python `zipfile`.

use std::io::{self, Write};

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;
const VERSION_NEEDED_STORE: u16 = 20;
const VERSION_MADE_BY_MSDOS: u16 = 20;
const FLAG_UTF8: u16 = 0x0800;
const METHOD_STORE: u16 = 0;

/// Compute standard IEEE 802.3 CRC-32 checksum.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Convert calendar components into MS-DOS (time, date) packed 16-bit values.
pub fn dos_time_date(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> (u16, u16) {
    let y = year.clamp(1980, 2107) - 1980;
    let m = month.clamp(1, 12);
    let d = day.clamp(1, 31);
    let h = hour.min(23);
    let min = minute.min(59);
    let s = (second.min(59)) / 2;
    let dos_time = (h << 11) | (min << 5) | s;
    let dos_date = (y << 9) | (m << 5) | d;
    (dos_time, dos_date)
}

struct CentralEntry {
    name: Vec<u8>,
    crc: u32,
    size: u32,
    local_header_offset: u32,
    dos_time: u16,
    dos_date: u16,
}

/// Streaming PKZIP Store (uncompressed) archive writer.
pub struct ZipStoreWriter<W: Write> {
    inner: W,
    offset: u64,
    entries: Vec<CentralEntry>,
}

impl<W: Write> ZipStoreWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            offset: 0,
            entries: Vec::new(),
        }
    }

    /// Add one stored file entry. `name` should use `/` separators.
    pub fn add_file(&mut self, name: &str, data: &[u8], dos_time: u16, dos_date: u16) -> io::Result<()> {
        let normalized = name.replace('\\', "/");
        let name_bytes = normalized.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip entry name too long"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip entry exceeds 4 GiB"))?;
        let local_offset = u32::try_from(self.offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip archive exceeds 4 GiB"))?;

        let crc = crc32(data);

        let mut hdr = [0u8; 30];
        hdr[0..4].copy_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        hdr[4..6].copy_from_slice(&VERSION_NEEDED_STORE.to_le_bytes());
        hdr[6..8].copy_from_slice(&FLAG_UTF8.to_le_bytes());
        hdr[8..10].copy_from_slice(&METHOD_STORE.to_le_bytes());
        hdr[10..12].copy_from_slice(&dos_time.to_le_bytes());
        hdr[12..14].copy_from_slice(&dos_date.to_le_bytes());
        hdr[14..18].copy_from_slice(&crc.to_le_bytes());
        hdr[18..22].copy_from_slice(&data_len.to_le_bytes());
        hdr[22..26].copy_from_slice(&data_len.to_le_bytes());
        hdr[26..28].copy_from_slice(&name_len.to_le_bytes());
        hdr[28..30].copy_from_slice(&0u16.to_le_bytes());

        self.inner.write_all(&hdr)?;
        self.inner.write_all(name_bytes)?;
        self.inner.write_all(data)?;

        self.offset += 30 + name_bytes.len() as u64 + data.len() as u64;
        self.entries.push(CentralEntry {
            name: name_bytes.to_vec(),
            crc,
            size: data_len,
            local_header_offset: local_offset,
            dos_time,
            dos_date,
        });
        Ok(())
    }

    /// Finalize the Central Directory and End of Central Directory record.
    pub fn finish(mut self) -> io::Result<W> {
        let cd_offset = u32::try_from(self.offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip central dir exceeds 4 GiB"))?;
        let entry_count = u16::try_from(self.entries.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many zip entries"))?;

        let mut cd_size: u64 = 0;
        for e in &self.entries {
            let name_len = e.name.len() as u16;
            let mut cd = [0u8; 46];
            cd[0..4].copy_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            cd[4..6].copy_from_slice(&VERSION_MADE_BY_MSDOS.to_le_bytes());
            cd[6..8].copy_from_slice(&VERSION_NEEDED_STORE.to_le_bytes());
            cd[8..10].copy_from_slice(&FLAG_UTF8.to_le_bytes());
            cd[10..12].copy_from_slice(&METHOD_STORE.to_le_bytes());
            cd[12..14].copy_from_slice(&e.dos_time.to_le_bytes());
            cd[14..16].copy_from_slice(&e.dos_date.to_le_bytes());
            cd[16..20].copy_from_slice(&e.crc.to_le_bytes());
            cd[20..24].copy_from_slice(&e.size.to_le_bytes());
            cd[24..28].copy_from_slice(&e.size.to_le_bytes());
            cd[28..30].copy_from_slice(&name_len.to_le_bytes());
            cd[30..32].copy_from_slice(&0u16.to_le_bytes()); // extra len
            cd[32..34].copy_from_slice(&0u16.to_le_bytes()); // comment len
            cd[34..36].copy_from_slice(&0u16.to_le_bytes()); // disk start
            cd[36..38].copy_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd[38..42].copy_from_slice(&0u32.to_le_bytes()); // external attrs
            cd[42..46].copy_from_slice(&e.local_header_offset.to_le_bytes());

            self.inner.write_all(&cd)?;
            self.inner.write_all(&e.name)?;
            cd_size += 46 + e.name.len() as u64;
        }

        let cd_size_u32 = u32::try_from(cd_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip central dir too big"))?;

        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&END_OF_CENTRAL_DIR_SIG.to_le_bytes());
        eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
        eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
        eocd[8..10].copy_from_slice(&entry_count.to_le_bytes());
        eocd[10..12].copy_from_slice(&entry_count.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size_u32.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        eocd[20..22].copy_from_slice(&0u16.to_le_bytes());

        self.inner.write_all(&eocd)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0x0000_0000);
    }

    #[test]
    fn pkzip_store_roundtrip_structure() {
        let mut buf = Vec::new();
        let (t, d) = dos_time_date(2026, 12, 20, 16, 45, 30);
        let mut zw = ZipStoreWriter::new(&mut buf);
        zw.add_file("MasterSaveData.sav", b"GVAS_MOCK_1", t, d).unwrap();
        zw.add_file("sub\\user_0.sav", b"GVAS_MOCK_2_LONGER", t, d).unwrap();
        zw.finish().unwrap();

        // Verify Local Header 1
        assert_eq!(&buf[0..4], &LOCAL_FILE_HEADER_SIG.to_le_bytes());
        // Verify EOCD at tail
        let eocd = &buf[buf.len() - 22..];
        assert_eq!(&eocd[0..4], &END_OF_CENTRAL_DIR_SIG.to_le_bytes());
        assert_eq!(u16::from_le_bytes([eocd[8], eocd[9]]), 2);
        assert_eq!(u16::from_le_bytes([eocd[10], eocd[11]]), 2);

        let cd_size = u32::from_le_bytes([eocd[12], eocd[13], eocd[14], eocd[15]]) as usize;
        let cd_off = u32::from_le_bytes([eocd[16], eocd[17], eocd[18], eocd[19]]) as usize;
        assert_eq!(cd_off + cd_size + 22, buf.len());
        assert_eq!(&buf[cd_off..cd_off + 4], &CENTRAL_DIR_HEADER_SIG.to_le_bytes());

        // Check normalized forward slash inside central directory.
        let cd_slice = &buf[cd_off..cd_off + cd_size];
        assert!(cd_slice.windows(14).any(|w| w == b"sub/user_0.sav"));
    }
}
