const INITIAL_STATE: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

static ROUND_CONSTANTS: [[u32; 4]; 16] = [
    [0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5],
    [0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5],
    [0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3],
    [0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174],
    [0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc],
    [0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da],
    [0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7],
    [0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967],
    [0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13],
    [0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85],
    [0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3],
    [0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070],
    [0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5],
    [0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3],
    [0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208],
    [0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2],
];

type Block = [u8; 64];
type CompressBlocks = fn(&mut [u32; 8], &[Block]);

#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    pending: Block,
    pending_len: usize,
    total_len: u64,
    compress_blocks: CompressBlocks,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self::with_backend(sha_instructions().unwrap_or(compress_portable))
    }

    fn with_backend(compress_blocks: CompressBlocks) -> Self {
        Self {
            state: INITIAL_STATE,
            pending: [0; 64],
            pending_len: 0,
            total_len: 0,
            compress_blocks,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.pending_len > 0 {
            let taken = data.len().min(64 - self.pending_len);
            let (head, rest) = data.split_at(taken);
            self.pending[self.pending_len..self.pending_len + taken].copy_from_slice(head);
            self.pending_len += taken;
            data = rest;
            if self.pending_len < 64 {
                return;
            }

            (self.compress_blocks)(&mut self.state, &[self.pending]);
            self.pending_len = 0;
        }

        let (blocks, tail) = data.as_chunks::<64>();
        if !blocks.is_empty() {
            (self.compress_blocks)(&mut self.state, blocks);
        }

        self.pending[..tail.len()].copy_from_slice(tail);
        self.pending_len = tail.len();
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let mut closing = [[0u8; 64]; 2];
        let closing_bytes = closing.as_flattened_mut();
        closing_bytes[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
        closing_bytes[self.pending_len] = 0x80;
        let block_count = if self.pending_len < 56 { 1 } else { 2 };
        let bit_len = self.total_len.wrapping_mul(8);
        closing_bytes[block_count * 64 - 8..block_count * 64]
            .copy_from_slice(&bit_len.to_be_bytes());
        (self.compress_blocks)(&mut self.state, &closing[..block_count]);

        let mut digest = [0u8; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }

        digest
    }
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }

    hasher.finalize()
}

fn compress_portable(state: &mut [u32; 8], blocks: &[Block]) {
    for block in blocks {
        let mut schedule = [0u32; 64];
        for (word, bytes) in schedule.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }

        for index in 16..64 {
            let near = schedule[index - 2];
            let far = schedule[index - 15];
            let near_sigma = near.rotate_right(17) ^ near.rotate_right(19) ^ (near >> 10);
            let far_sigma = far.rotate_right(7) ^ far.rotate_right(18) ^ (far >> 3);
            schedule[index] = schedule[index - 16]
                .wrapping_add(far_sigma)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(near_sigma);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (word, constant) in schedule.iter().zip(ROUND_CONSTANTS.as_flattened()) {
            let e_sigma = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let first = h
                .wrapping_add(e_sigma)
                .wrapping_add(choice)
                .wrapping_add(*constant)
                .wrapping_add(*word);
            let a_sigma = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(first);
            d = c;
            c = b;
            b = a;
            a = first.wrapping_add(a_sigma).wrapping_add(majority);
        }

        for (word, added) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(added);
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn sha_instructions() -> Option<CompressBlocks> {
    let supported = is_x86_feature_detected!("sha")
        && is_x86_feature_detected!("ssse3")
        && is_x86_feature_detected!("sse4.1");
    supported.then_some(|state, blocks| unsafe { x86::compress_sha_ni(state, blocks) })
}

#[cfg(not(target_arch = "x86_64"))]
fn sha_instructions() -> Option<CompressBlocks> {
    None
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::{Block, ROUND_CONSTANTS};
    use std::arch::x86_64::*;

    #[target_feature(enable = "sha,ssse3,sse4.1")]
    pub fn compress_sha_ni(state: &mut [u32; 8], blocks: &[Block]) {
        let byte_swap = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);
        let [a, b, c, d, e, f, g, h] = state.map(|word| word as i32);
        let mut abef = _mm_set_epi32(a, b, e, f);
        let mut cdgh = _mm_set_epi32(c, d, g, h);

        for block in blocks {
            let abef_before = abef;
            let cdgh_before = cdgh;
            let mut schedule = [_mm_setzero_si128(); 4];
            for (words, bytes) in schedule.iter_mut().zip(block.as_chunks::<16>().0) {
                let loaded = unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) };
                *words = _mm_shuffle_epi8(loaded, byte_swap);
            }

            for (group, constants) in ROUND_CONSTANTS.iter().enumerate() {
                let [w0, w1, w2, w3] = schedule;
                let constants = unsafe { _mm_loadu_si128(constants.as_ptr().cast()) };
                let low = _mm_add_epi32(w0, constants);
                cdgh = _mm_sha256rnds2_epu32(cdgh, abef, low);
                abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32::<0x0E>(low));
                if group < 12 {
                    let partial =
                        _mm_add_epi32(_mm_sha256msg1_epu32(w0, w1), _mm_alignr_epi8::<4>(w3, w2));
                    schedule = [w1, w2, w3, _mm_sha256msg2_epu32(partial, w3)];
                } else {
                    schedule = [w1, w2, w3, w0];
                }
            }

            abef = _mm_add_epi32(abef, abef_before);
            cdgh = _mm_add_epi32(cdgh, cdgh_before);
        }

        *state = [
            _mm_extract_epi32::<3>(abef) as u32,
            _mm_extract_epi32::<2>(abef) as u32,
            _mm_extract_epi32::<3>(cdgh) as u32,
            _mm_extract_epi32::<2>(cdgh) as u32,
            _mm_extract_epi32::<1>(abef) as u32,
            _mm_extract_epi32::<0>(abef) as u32,
            _mm_extract_epi32::<1>(cdgh) as u32,
            _mm_extract_epi32::<0>(cdgh) as u32,
        ];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(digest: [u8; 32]) -> String {
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn digest_with(backend: CompressBlocks, data: &[u8], piece_len: usize) -> [u8; 32] {
        let mut hasher = Sha256::with_backend(backend);
        for piece in data.chunks(piece_len) {
            hasher.update(piece);
        }

        hasher.finalize()
    }

    #[test]
    fn portable_code_matches_published_vectors() {
        let cases: [(&[u8], &str); 3] = [
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ];
        for (message, expected) in cases {
            assert_eq!(hex(digest_with(compress_portable, message, 64)), expected);
        }
    }

    #[test]
    fn sha_instructions_match_portable_code() {
        let Some(accelerated) = sha_instructions() else {
            eprintln!("SHA instructions are not available on this processor");
            return;
        };
        let data: Vec<u8> = (0..5000u32)
            .map(|index| (index.wrapping_mul(2_654_435_761) >> 23) as u8)
            .collect();
        for len in (0..300).chain([1000, 4095, 4096, 4097, 5000]) {
            let expected = digest_with(compress_portable, &data[..len], len.max(1));
            for piece_len in [1, 7, 63, 64, 65, 200, 5000] {
                assert_eq!(
                    digest_with(accelerated, &data[..len], piece_len),
                    expected,
                    "len {len} piece {piece_len}"
                );
                assert_eq!(
                    digest_with(compress_portable, &data[..len], piece_len),
                    expected,
                    "len {len} piece {piece_len}"
                );
            }
        }
    }
}
