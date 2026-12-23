//! Pure-Rust RFC 1950 (zlib) + RFC 1951 (DEFLATE) decompressor with zero external dependencies.

const MAX_BITS: usize = 15;
const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, bit_buf: 0, bit_cnt: 0 }
    }

    fn read_bit(&mut self) -> Result<u32, String> {
        if self.bit_cnt == 0 {
            if self.pos >= self.data.len() {
                return Err("unexpected EOF in deflate stream".into());
            }
            self.bit_buf = self.data[self.pos] as u32;
            self.pos += 1;
            self.bit_cnt = 8;
        }
        let bit = self.bit_buf & 1;
        self.bit_buf >>= 1;
        self.bit_cnt -= 1;
        Ok(bit)
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        while self.bit_cnt < n {
            if self.pos >= self.data.len() {
                return Err("unexpected EOF reading deflate bits".into());
            }
            self.bit_buf |= (self.data[self.pos] as u32) << self.bit_cnt;
            self.pos += 1;
            self.bit_cnt += 8;
        }
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
    }

    fn read_u16_le(&mut self) -> Result<u16, String> {
        self.align_byte();
        if self.pos + 2 > self.data.len() {
            return Err("unexpected EOF reading u16".into());
        }
        let v = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn read_u32_be(&mut self) -> Result<u32, String> {
        self.align_byte();
        if self.pos + 4 > self.data.len() {
            return Err("unexpected EOF reading zlib checksum".into());
        }
        let v = u32::from_be_bytes([
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }
}

struct Huffman {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl Huffman {
    fn build(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &len in lengths {
            if len as usize > MAX_BITS {
                return Err("huffman code length exceeds 15".into());
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0usize; MAX_BITS + 1];
        let mut total = 0usize;
        let mut left: i32 = 1;
        for bits in 1..=MAX_BITS {
            left = left.saturating_mul(2) - counts[bits] as i32;
            if left < 0 {
                return Err("over-subscribed huffman tree".into());
            }
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let slot = offsets[len as usize];
                symbols[slot] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for len in 1..=MAX_BITS {
            code = (code << 1) | (br.read_bit()? as i32);
            let count = self.counts[len] as i32;
            if code >= first && (code - first) < count {
                let idx = index + (code - first) as usize;
                return self
                    .symbols
                    .get(idx)
                    .copied()
                    .ok_or_else(|| "huffman symbol index out of bounds".into());
            }
            index += count as usize;
            first = (first + count) << 1;
        }
        Err("invalid huffman code in deflate stream".into())
    }
}

fn decode_huffman_block(
    br: &mut BitReader<'_>,
    litlen: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<(), String> {
    loop {
        let sym = litlen.decode(br)?;
        if sym < 256 {
            if out.len() >= max_output_bytes {
                return Err(format!("zlib output exceeds max limit of {max_output_bytes} bytes"));
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let lidx = (sym as usize).checked_sub(257).ok_or("bad length sym")?;
            if lidx >= LEN_BASE.len() {
                return Err("invalid length symbol".into());
            }
            let length = LEN_BASE[lidx] as usize + br.read_bits(LEN_EXTRA[lidx] as u32)? as usize;
            let dsym = dist.decode(br)? as usize;
            if dsym >= DIST_BASE.len() {
                return Err("invalid distance symbol".into());
            }
            let distance = DIST_BASE[dsym] as usize + br.read_bits(DIST_EXTRA[dsym] as u32)? as usize;
            if distance == 0 || distance > out.len() {
                return Err("deflate backreference out of bounds".into());
            }
            if out.len().saturating_add(length) > max_output_bytes {
                return Err(format!("zlib output exceeds max limit of {max_output_bytes} bytes"));
            }
            for _ in 0..length {
                let b = out[out.len() - distance];
                out.push(b);
            }
        }
    }
}

pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

pub fn zlib_decompress(input: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, String> {
    if input.len() < 6 {
        return Err("zlib stream too short".into());
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0F) != 8 {
        return Err("unsupported zlib compression method".into());
    }
    if (((cmf as u16) << 8) | flg as u16) % 31 != 0 {
        return Err("invalid zlib header checksum".into());
    }
    if (flg & 0x20) != 0 {
        return Err("preset zlib dictionaries are not supported".into());
    }

    let mut br = BitReader::new(&input[2..]);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bit()?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let len = br.read_u16_le()?;
                let nlen = br.read_u16_le()?;
                if len != !nlen {
                    return Err("corrupt stored deflate block length".into());
                }
                let end = br
                    .pos
                    .checked_add(len as usize)
                    .ok_or("stored deflate block offset overflow")?;
                if end > br.data.len() {
                    return Err("truncated stored deflate block".into());
                }
                if out.len().saturating_add(len as usize) > max_output_bytes {
                    return Err(format!("zlib output exceeds max limit of {max_output_bytes} bytes"));
                }
                out.extend_from_slice(&br.data[br.pos..end]);
                br.pos = end;
            }
            1 => {
                let mut ll = [8u8; 288];
                ll[144..256].fill(9);
                ll[256..280].fill(7);
                let dist = [5u8; 32];
                let hl = Huffman::build(&ll)?;
                let hd = Huffman::build(&dist)?;
                decode_huffman_block(&mut br, &hl, &hd, &mut out, max_output_bytes)?;
            }
            2 => {
                let hlit = br.read_bits(5)? as usize + 257;
                let hdist = br.read_bits(5)? as usize + 1;
                let hclen = br.read_bits(4)? as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err("invalid dynamic huffman header counts".into());
                }
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                }
                let cl_tree = Huffman::build(&cl_lens)?;
                let total = hlit + hdist;
                let mut lengths = Vec::with_capacity(total);
                while lengths.len() < total {
                    let sym = cl_tree.decode(&mut br)?;
                    match sym {
                        0..=15 => lengths.push(sym as u8),
                        16 => {
                            let prev = *lengths.last().ok_or("repeat without prior code length")?;
                            let rep = br.read_bits(2)? as usize + 3;
                            if lengths.len() + rep > total {
                                return Err("huffman code-length overflow".into());
                            }
                            lengths.extend(std::iter::repeat(prev).take(rep));
                        }
                        17 => {
                            let rep = br.read_bits(3)? as usize + 3;
                            if lengths.len() + rep > total {
                                return Err("huffman code-length overflow".into());
                            }
                            lengths.extend(std::iter::repeat(0u8).take(rep));
                        }
                        18 => {
                            let rep = br.read_bits(7)? as usize + 11;
                            if lengths.len() + rep > total {
                                return Err("huffman code-length overflow".into());
                            }
                            lengths.extend(std::iter::repeat(0u8).take(rep));
                        }
                        _ => return Err("invalid code-length symbol".into()),
                    }
                }
                if lengths.len() != total {
                    return Err("huffman code-length overflow".into());
                }
                let hl = Huffman::build(&lengths[..hlit])?;
                let hd = Huffman::build(&lengths[hlit..])?;
                decode_huffman_block(&mut br, &hl, &hd, &mut out, max_output_bytes)?;
            }
            _ => return Err("reserved deflate block type 3".into()),
        }
        if bfinal == 1 {
            break;
        }
    }

    let expected_adler = br.read_u32_be()?;
    let actual_adler = adler32(&out);
    if expected_adler != actual_adler {
        return Err(format!(
            "zlib adler32 mismatch: expected {expected_adler:#010x}, got {actual_adler:#010x}"
        ));
    }
    Ok(out)
}
