//! Ogg pages (RFC 3533): the container an Ogg Opus stream goes out in.

/// Where a page stands in its logical stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The first page: the stream's head packet alone.
    First,
    Middle,
    /// The last page: the stream ends after it.
    Last,
}

/// One logical stream; pages come out numbered in order.
pub struct Stream {
    serial: u32,
    sequence: u32,
}

impl Stream {
    pub fn new(serial: u32) -> Stream {
        Stream { serial, sequence: 0 }
    }

    /// A page of whole `packets`; `granule` is the stream's position after
    /// the last of them. They fit in one page: at most 255 lacing values.
    pub fn page(&mut self, packets: &[Vec<u8>], granule: u64, place: Place) -> Vec<u8> {
        let lacing: Vec<u8> = packets.iter().flat_map(|p| lacing_of(p.len())).collect();
        assert!(lacing.len() <= 255, "packets that need {} lacing values do not fit one page", lacing.len());
        let flags = match place {
            Place::First => 0x02,
            Place::Middle => 0,
            Place::Last => 0x04,
        };
        let mut page = b"OggS".to_vec();
        page.push(0); // version
        page.push(flags);
        page.extend(granule.to_le_bytes());
        page.extend(self.serial.to_le_bytes());
        page.extend(self.sequence.to_le_bytes());
        page.extend([0; 4]); // the checksum, filled in below
        page.push(lacing.len() as u8);
        page.extend(lacing);
        packets.iter().for_each(|p| page.extend(p));
        let sum = crc(&page);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        self.sequence += 1;
        page
    }
}

/// A packet's length as lacing values: 255s, then the rest, which is 0
/// when the length is a multiple of 255.
fn lacing_of(len: usize) -> impl Iterator<Item = u8> {
    std::iter::repeat_n(255, len / 255).chain([(len % 255) as u8])
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
}

const CRC: [u32; 256] = crc_table();

/// Ogg's checksum: CRC-32 with polynomial 0x04c11db7, starting at 0, not reflected.
fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |c, &b| (c << 8) ^ CRC[((c >> 24) as u8 ^ b) as usize])
}

/// A page as a player reads it back: for the tests of what is sent.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub place: Place,
    pub granule: u64,
    pub serial: u32,
    pub sequence: u32,
    pub packets: Vec<Vec<u8>>,
}

/// The pages of a stream of bytes; it ends with whole pages.
#[cfg(test)]
pub fn read_pages(mut bytes: &[u8]) -> Vec<Read> {
    let mut pages = vec![];
    while !bytes.is_empty() {
        assert_eq!(&bytes[..4], b"OggS", "a page starts where the last ended");
        let n = bytes[26] as usize;
        let len = 27 + n + bytes[27..27 + n].iter().map(|&l| l as usize).sum::<usize>();
        let page = &bytes[..len];
        let mut zeroed = page.to_vec();
        zeroed[22..26].fill(0);
        assert_eq!(crc(&zeroed).to_le_bytes(), page[22..26], "the checksum holds");
        let place = match page[5] {
            0x02 => Place::First,
            0x04 => Place::Last,
            _ => Place::Middle,
        };
        let num = |i: usize| u32::from_le_bytes(page[i..i + 4].try_into().unwrap());
        let granule = u64::from_le_bytes(page[6..14].try_into().unwrap());
        pages.push(Read { place, granule, serial: num(14), sequence: num(18), packets: tests::packets_of(page) });
        bytes = &bytes[len..];
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packets of a page, read back as a player reads them.
    pub fn packets_of(page: &[u8]) -> Vec<Vec<u8>> {
        let n = page[26] as usize;
        let (lacing, mut body) = (&page[27..27 + n], &page[27 + n..]);
        let mut out = vec![];
        let mut len = 0;
        for &l in lacing {
            len += l as usize;
            if l < 255 {
                out.push(body[..len].to_vec());
                body = &body[len..];
                len = 0;
            }
        }
        assert!(body.is_empty());
        out
    }

    #[test]
    fn its_checksum_is_the_one_ffmpeg_writes() {
        let page = hex("4f67675300020000000000000000b6c4ab08000000008cf159d601134f707573486561640101380180bb0000000000");
        let mut zeroed = page.clone();
        zeroed[22..26].fill(0);
        assert_eq!(crc(&zeroed).to_le_bytes(), page[22..26]);
        let mut s = Stream::new(0x08ab_c4b6);
        assert_eq!(s.page(&[page[28..].to_vec()], 0, Place::First), page, "the same head makes the same page");
    }

    #[test]
    fn a_page_carries_its_packets_whole_and_in_order() {
        let packets = vec![vec![1; 10], vec![2; 255], vec![3; 600], vec![]];
        let mut s = Stream::new(7);
        let first = s.page(&packets[..1], 0, Place::First);
        let page = s.page(&packets, 1920, Place::Last);
        assert_eq!(packets_of(&page), packets);
        assert_eq!(page[5], 0x04, "the last page ends the stream");
        assert_eq!(first[5], 0x02, "the first begins it");
        assert_eq!(u64::from_le_bytes(page[6..14].try_into().unwrap()), 1920);
        assert_eq!(u32::from_le_bytes(page[18..22].try_into().unwrap()), 1, "pages are numbered");
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
}
