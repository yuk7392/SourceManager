pub const MIN_CHUNK: usize = 64 * 1024;
pub const MAX_CHUNK: usize = 1024 * 1024;

const GEAR_SEED: u64 = 0x534D_4344_4376_3031;
const CUT_SHIFT: u32 = 64 - 18;

static GEAR: [u64; 256] = build_gear();

const fn build_gear() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state = GEAR_SEED;
    let mut index = 0;
    while index < 256 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[index] = mixed ^ (mixed >> 31);
        index += 1;
    }

    table
}

#[derive(Debug, Clone, Default)]
pub struct Chunker {
    chunk_len: usize,
    hash: u64,
}

impl Chunker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, data: &[u8]) -> Option<usize> {
        let skipped = MIN_CHUNK.saturating_sub(self.chunk_len).min(data.len());
        let scan_end = (MAX_CHUNK - self.chunk_len).min(data.len());
        let mut hash = self.hash;
        for (offset, &byte) in data[skipped..scan_end].iter().enumerate() {
            hash = (hash << 1).wrapping_add(GEAR[byte as usize]);
            if hash >> CUT_SHIFT == 0 {
                *self = Self::default();
                return Some(skipped + offset + 1);
            }
        }

        if self.chunk_len + scan_end == MAX_CHUNK {
            *self = Self::default();
            return Some(scan_end);
        }

        self.chunk_len += scan_end;
        self.hash = hash;
        None
    }
}
