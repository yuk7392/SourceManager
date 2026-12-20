use sourcemanager::codec::chunker::{Chunker, MAX_CHUNK, MIN_CHUNK};
use sourcemanager::codec::crc32::crc32;
use sourcemanager::codec::deflate::{DeflateError, compress, decompress};
use sourcemanager::codec::sha256::{Sha256, sha256};
use std::collections::HashSet;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len + 8);
        while bytes.len() < len {
            bytes.extend_from_slice(&self.next().to_le_bytes());
        }

        bytes.truncate(len);
        bytes
    }

    fn words(&mut self, vocabulary: &[&str], len: usize) -> Vec<u8> {
        let mut text = Vec::with_capacity(len + 32);
        while text.len() < len {
            text.extend_from_slice(vocabulary[self.below(vocabulary.len())].as_bytes());
            text.push(if self.below(9) == 0 { b'\n' } else { b' ' });
        }

        text.truncate(len);
        text
    }
}

const ENGLISH: [&str; 12] = [
    "let",
    "mut",
    "fn",
    "return",
    "commit",
    "branch",
    "self.state",
    "=",
    "{",
    "}",
    "->",
    "0x1F",
];
const KOREAN: [&str; 8] = [
    "저장",
    "하지",
    "않은",
    "변경을",
    "브랜치에",
    "보관하고",
    "되돌리면",
    "그대로다",
];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

fn pack_bits(fields: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut used = 0;
    for &(value, count) in fields {
        for bit in 0..count {
            if used % 8 == 0 {
                bytes.push(0);
            }

            let last = bytes.len() - 1;
            bytes[last] |= ((value >> bit & 1) as u8) << (used % 8);
            used += 1;
        }
    }

    bytes
}

fn assert_round_trip(label: &str, data: &[u8]) -> usize {
    let packed = compress(data);
    let restored = decompress(&packed, data.len());
    assert!(
        restored.as_deref() == Ok(data),
        "{label}: {} bytes did not round trip, {:?}",
        data.len(),
        restored.err()
    );
    packed.len()
}

#[test]
fn sha256_matches_published_vectors() {
    assert_eq!(
        hex(&sha256(&[])),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&sha256(&[b"a", b"", b"bc"])),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(&[
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmn",
            b"hijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
        ])),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );

    let mut hasher = Sha256::new();
    for _ in 0..1000 {
        hasher.update(&[b'a'; 1000]);
    }

    assert_eq!(
        hex(&hasher.finalize()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn crc32_matches_published_vectors() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(
        crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414F_A339
    );
}

#[test]
fn crc32_matches_the_bitwise_definition_at_every_length_and_start() {
    let bytes = reference_text();
    for start in 0..8 {
        for end in start..start + 70 {
            let slice = &bytes[start..end];
            let expected = !slice.iter().fold(u32::MAX, |crc, &byte| {
                (0..8).fold(crc ^ byte as u32, |value, _| {
                    (value >> 1) ^ (0xEDB8_8320 * (value & 1))
                })
            });
            assert_eq!(crc32(slice), expected, "{start}..{end}");
        }
    }
}

#[test]
#[ignore = "measures time"]
fn crc32_speed() {
    let bytes = vec![0x5A; 1 << 20];
    for length in [52, 4096, 1 << 20] {
        let rounds = (1 << 30) / length;
        let started = std::time::Instant::now();
        let mut sum = 0u32;
        for _ in 0..rounds {
            sum ^= crc32(std::hint::black_box(&bytes[..length]));
        }

        std::hint::black_box(sum);
        let speed = (rounds * length) as f64 / started.elapsed().as_secs_f64() / 1e9;
        println!("{length} bytes: {speed:.2}GB/s");
    }
}

fn reference_text() -> Vec<u8> {
    let mut once = b"Version control keeps every change. ".repeat(6);
    once.extend(0..64u8);
    once.extend_from_slice(b"every change keeps control.");
    once.repeat(3)
}

#[test]
fn streams_written_by_zlib_are_read() {
    let fixed = "0b4b2d2acecccf5348cecf2b29cacf51c84e4d2d2856482d4b2daa5448ce48cc4b4fd553081b826a\
                 181899985958d9d83938b9b87978f9f8050485844544c5c42524a5a46564e5e4151495945554d5d4\
                 3534b5b47574f5f40d0c8d8c4d4ccdcc2d2cadac6d6cedec914d835a00b54e6fb0797534c8866390\
                 0100";
    let dynamic = "0b4b2d2acecccf5348cecf2b29cacf51c84e4d2d2856482d4b2daa5448ce48cc4b4fd553081b82\
                   6a181899985958d9d83938b9b87978f9f8050485844544c5c42524a5a46564e5e4151495945554\
                   d5d43534b5b47574f5f40d0c8d8c4d4ccdcc2d2cadac6d6cedec914d835a00b54e2f6c34c84683\
                   8ce6410600";
    let expected = reference_text();
    assert_eq!(
        decompress(&unhex(fixed), expected.len()).as_deref(),
        Ok(&expected[..])
    );
    assert_eq!(
        decompress(&unhex(dynamic), expected.len()).as_deref(),
        Ok(&expected[..])
    );
    assert_eq!(decompress(&[3, 0], 0), Ok(Vec::new()));
    assert_eq!(decompress(&[1, 0, 0, 0xFF, 0xFF], 0), Ok(Vec::new()));
    assert_eq!(decompress(b"\x01\x02\x00\xFD\xFFhi", 2), Ok(b"hi".to_vec()));
    assert_eq!(
        decompress(b"\x00\x01\x00\xFE\xFFh\x01\x01\x00\xFE\xFFi", 2),
        Ok(b"hi".to_vec())
    );
}

#[test]
fn every_kind_of_content_round_trips() {
    let mut random = Random(11);
    for len in [
        0, 1, 2, 3, 4, 5, 7, 8, 9, 100, 257, 258, 259, 1000, 32_767, 32_768, 32_769, 65_534,
        65_535, 65_536, 65_537, 200_000,
    ] {
        assert_round_trip("random", &random.bytes(len));
        assert_round_trip("source", &random.words(&ENGLISH, len));
        assert_round_trip("korean", &random.words(&KOREAN, len));
        assert_round_trip("zeros", &vec![0; len]);
        for period in [2, 3, 5, 7, 8, 13, 15, 16, 17, 31, 255, 300] {
            let unit = random.bytes(period);
            let repeated: Vec<u8> = unit.into_iter().cycle().take(len).collect();
            assert_round_trip("repeated", &repeated);
        }
    }

    for distance in [32_767, 32_768, 32_769] {
        let unit = random.bytes(distance);
        let size = assert_round_trip("window", &unit.repeat(3));
        assert_eq!(
            size < distance * 3 / 2,
            distance <= 32_768,
            "{distance} gave {size}"
        );
    }

    let mut mixed = random.bytes(150_000);
    mixed.extend(random.words(&ENGLISH, 150_000));
    mixed.extend(vec![7; 150_000]);
    mixed.extend(random.bytes(150_000));
    assert!(assert_round_trip("mixed", &mixed) < 360_000);
}

#[test]
fn many_lengths_near_the_start_round_trip() {
    let mut random = Random(3);
    for len in 0..600 {
        assert_round_trip("source", &random.words(&ENGLISH, len));
        let narrow: Vec<u8> = random.bytes(len).iter().map(|byte| byte % 3).collect();
        assert_round_trip("narrow", &narrow);
    }
}

#[test]
fn very_uneven_symbol_counts_stay_within_code_length_limits() {
    let mut counts = vec![1usize, 1];
    while counts.len() < 24 {
        counts.push(counts[counts.len() - 1] + counts[counts.len() - 2]);
    }

    let mut data: Vec<u8> = counts
        .iter()
        .enumerate()
        .flat_map(|(symbol, &count)| vec![symbol as u8 * 9; count])
        .collect();
    let mut random = Random(5);
    for index in (1..data.len()).rev() {
        data.swap(index, random.below(index + 1));
    }

    assert_round_trip("fibonacci", &data);
}

#[test]
fn content_that_does_not_shrink_grows_only_by_block_headers() {
    let data = Random(21).bytes(1 << 20);
    assert!(assert_round_trip("random", &data) <= data.len() + 100);
}

#[test]
fn damaged_streams_report_what_is_wrong() {
    let cases: [(&str, Vec<u8>, usize, DeflateError); 12] = [
        ("empty input", vec![], 0, DeflateError::Truncated),
        (
            "reserved block type",
            pack_bits(&[(1, 1), (3, 2)]),
            0,
            DeflateError::InvalidBlockType,
        ),
        (
            "stored length check",
            vec![1, 2, 0, 0xFC, 0xFF, b'h', b'i'],
            2,
            DeflateError::InvalidStoredLength,
        ),
        (
            "stored bytes missing",
            vec![1, 2, 0, 0xFD, 0xFF, b'h'],
            2,
            DeflateError::Truncated,
        ),
        (
            "stored bytes beyond the length",
            vec![1, 2, 0, 0xFD, 0xFF, b'h', b'i'],
            1,
            DeflateError::LengthMismatch,
        ),
        (
            "shorter than the length",
            vec![3, 0],
            1,
            DeflateError::LengthMismatch,
        ),
        (
            "bytes after the end",
            vec![3, 0, 0],
            0,
            DeflateError::TrailingData,
        ),
        (
            "distance before the start",
            pack_bits(&[(1, 1), (1, 2), (0x40, 7), (0, 5), (0, 7)]),
            3,
            DeflateError::InvalidDistance,
        ),
        (
            "length symbol 286",
            pack_bits(&[(1, 1), (1, 2), (0b0110_0011, 8), (0, 5), (0, 7)]),
            258,
            DeflateError::InvalidSymbol,
        ),
        (
            "too many length symbols",
            pack_bits(&[(1, 1), (2, 2), (30, 5), (0, 5), (0, 4), (0, 12)]),
            1,
            DeflateError::InvalidCodeLengths,
        ),
        (
            "oversubscribed code",
            pack_bits(&[(1, 1), (2, 2), (0, 5), (0, 5), (0, 4), (0o1111, 12)]),
            1,
            DeflateError::InvalidCodeLengths,
        ),
        (
            "more output than the input can hold",
            vec![3, 0],
            usize::MAX,
            DeflateError::LengthMismatch,
        ),
    ];
    for (label, stream, raw_len, expected) in cases {
        assert_eq!(decompress(&stream, raw_len), Err(expected), "{label}");
    }
}

#[test]
fn wrong_lengths_and_cut_streams_are_rejected() {
    let mut random = Random(8);
    for data in [
        random.words(&ENGLISH, 3000),
        random.words(&KOREAN, 3000),
        random.bytes(500),
        vec![9; 3000],
    ] {
        let packed = compress(&data);
        for cut in 0..packed.len() {
            assert!(decompress(&packed[..cut], data.len()).is_err(), "cut {cut}");
        }

        for raw_len in [0, 1, data.len() - 1, data.len() + 1, data.len() + 5000] {
            assert_eq!(
                decompress(&packed, raw_len),
                Err(DeflateError::LengthMismatch)
            );
        }

        let mut extended = packed;
        extended.push(0);
        assert_eq!(
            decompress(&extended, data.len()),
            Err(DeflateError::TrailingData)
        );
    }
}

#[test]
fn corrupted_and_random_streams_never_panic() {
    let mut random = Random(77);
    let mut streams: Vec<(Vec<u8>, usize)> = [300, 2000, 20_000]
        .iter()
        .flat_map(|&len| [random.words(&ENGLISH, len), random.words(&KOREAN, len)])
        .map(|data| (compress(&data), data.len()))
        .collect();
    streams.push((compress(&random.bytes(800)), 800));

    for round in 0..20_000 {
        let (stream, raw_len) = &streams[round % streams.len()];
        let mut damaged = stream.clone();
        for _ in 0..1 + random.below(4) {
            let reach = if round % 2 == 0 {
                damaged.len().min(60)
            } else {
                damaged.len()
            };
            let at = random.below(reach);
            damaged[at] ^= 1 << random.below(8);
        }

        if let Ok(output) = decompress(&damaged, *raw_len) {
            assert_eq!(output.len(), *raw_len);
        }

        let len = 1 + random.below(200);
        let mut noise = random.bytes(len);
        noise[0] = noise[0] & !6 | if round % 3 == 0 { 2 } else { 4 };
        let raw_len = random.below(5000);
        if let Ok(output) = decompress(&noise, raw_len) {
            assert_eq!(output.len(), raw_len);
        }
    }
}

fn cuts(data: &[u8], mut piece_len: impl FnMut() -> usize) -> Vec<usize> {
    let mut chunker = Chunker::new();
    let mut ends = Vec::new();
    let mut position = 0;
    while position < data.len() {
        let end = data.len().min(position + piece_len());
        match chunker.feed(&data[position..end]) {
            Some(used) => {
                position += used;
                ends.push(position);
            }
            None => position = end,
        }
    }

    ends
}

fn chunk_ids(data: &[u8]) -> HashSet<[u8; 32]> {
    let mut start = 0;
    let mut ends = cuts(data, || usize::MAX >> 1);
    ends.push(data.len());
    ends.into_iter()
        .map(|end| {
            let id = sha256(&[&data[start..end]]);
            start = end;
            id
        })
        .collect()
}

#[test]
fn chunk_boundaries_are_the_ones_fixed_for_format_version_1() {
    let data = Random(1).bytes(4 << 20);
    let expected = [
        209_683, 391_053, 581_852, 676_558, 1_003_153, 1_108_743, 1_570_265, 1_638_848, 2_371_166,
        2_456_883, 2_816_688, 3_054_061, 3_247_766, 3_817_629, 3_898_790,
    ];
    assert_eq!(cuts(&data, || data.len()), expected);

    let mut random = Random(9);
    for limit in [2, 1000, 70_000, 3_000_000] {
        assert_eq!(
            cuts(&data, || 1 + random.below(limit)),
            expected,
            "pieces up to {limit}"
        );
    }
}

#[test]
fn chunk_sizes_stay_between_the_limits() {
    assert_eq!(Chunker::new().feed(&[]), None);
    assert_eq!(Chunker::new().feed(&vec![0; MIN_CHUNK]), None);
    assert_eq!(Chunker::new().feed(&vec![0; MAX_CHUNK - 1]), None);
    assert_eq!(
        cuts(&vec![0; MAX_CHUNK * 2 + 5], || 4096),
        [MAX_CHUNK, MAX_CHUNK * 2]
    );

    let mut start = 0;
    for end in cuts(&Random(4).bytes(24 << 20), || 1 << 20) {
        assert!((MIN_CHUNK + 1..=MAX_CHUNK).contains(&(end - start)));
        start = end;
    }
}

#[test]
fn inserting_bytes_in_the_middle_changes_only_nearby_chunks() {
    let original = Random(6).bytes(24 << 20);
    let before = chunk_ids(&original);
    for (at, inserted) in [(12 << 20, 1), (5_000_003, 7), (20_000_000, 100)] {
        let mut edited = original.clone();
        edited.splice(at..at, vec![0x5A; inserted]);
        let added = chunk_ids(&edited).difference(&before).count();
        assert!(
            (1..=4).contains(&added),
            "{added} of {} chunks changed",
            before.len()
        );
    }
}
