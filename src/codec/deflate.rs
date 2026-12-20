const END_OF_BLOCK: usize = 256;
const FIRST_LENGTH_SYMBOL: usize = 257;
const LITLEN_SYMBOLS: usize = 286;
const DISTANCE_SYMBOLS: usize = 30;
const WINDOW: usize = 32 * 1024;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_STORED: usize = 65_535;
const STORED_HEADER_BITS: usize = 40;
const REPEAT_PREVIOUS: u8 = 16;
const REPEAT_ZERO_SHORT: u8 = 17;
const REPEAT_ZERO_LONG: u8 = 18;
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];
static LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
static LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
static DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
static DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
static LENGTH_INDEX: [u8; MAX_MATCH + 1] = build_length_index();
static FIXED_LITLEN_LENGTHS: [u8; 288] = build_fixed_litlen_lengths();
static FIXED_DISTANCE_LENGTHS: [u8; 32] = [5; 32];

const fn build_length_index() -> [u8; MAX_MATCH + 1] {
    let mut table = [0u8; MAX_MATCH + 1];
    let mut length = MIN_MATCH;
    let mut index = 0;
    while length <= MAX_MATCH {
        while index + 1 < LENGTH_BASE.len() && LENGTH_BASE[index + 1] as usize <= length {
            index += 1;
        }

        table[length] = index as u8;
        length += 1;
    }

    table
}

const fn build_fixed_litlen_lengths() -> [u8; 288] {
    let mut lengths = [8u8; 288];
    let mut symbol = 144;
    while symbol < 280 {
        lengths[symbol] = if symbol < 256 { 9 } else { 7 };
        symbol += 1;
    }

    lengths
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeflateError {
    Truncated,
    TrailingData,
    InvalidBlockType,
    InvalidStoredLength,
    InvalidCodeLengths,
    InvalidSymbol,
    InvalidDistance,
    LengthMismatch,
}

pub use decoder::decompress;
pub use encoder::compress;

mod decoder {
    use super::*;

    const MAX_EXPANSION: usize = 1032;
    const LITLEN_ROOT_BITS: u32 = 11;
    const DISTANCE_ROOT_BITS: u32 = 8;
    const PRECODE_ROOT_BITS: u32 = 7;
    const LITLEN_ENTRIES: usize = 4096;
    const DISTANCE_ENTRIES: usize = 1024;
    const PRECODE_ENTRIES: usize = 128;
    const COPY_STEP: usize = 16;
    const OUTPUT_MARGIN: usize = 4;
    const INPUT_MARGIN: usize = 16;

    const LITERAL: u32 = 1 << 31;
    const SPECIAL: u32 = 1 << 15;
    const SUBTABLE: u32 = 1 << 14;
    const END: u32 = 1 << 13;
    const VALUE_SHIFT: u32 = 16;
    const CODE_BITS_SHIFT: u32 = 8;

    static LITLEN_MEANING: [u32; 288] = litlen_meaning();
    static DISTANCE_MEANING: [u32; 32] = distance_meaning();
    static PRECODE_MEANING: [u32; 19] = precode_meaning();

    const fn litlen_meaning() -> [u32; 288] {
        let mut meaning = [SPECIAL; 288];
        let mut symbol = 0;
        while symbol < END_OF_BLOCK {
            meaning[symbol] = LITERAL | ((symbol as u32) << VALUE_SHIFT);
            symbol += 1;
        }

        meaning[END_OF_BLOCK] = SPECIAL | END;
        let mut index = 0;
        while index < LENGTH_BASE.len() {
            meaning[FIRST_LENGTH_SYMBOL + index] =
                ((LENGTH_BASE[index] as u32) << VALUE_SHIFT) | LENGTH_EXTRA[index] as u32;
            index += 1;
        }

        meaning
    }

    const fn distance_meaning() -> [u32; 32] {
        let mut meaning = [SPECIAL; 32];
        let mut index = 0;
        while index < DISTANCE_BASE.len() {
            meaning[index] =
                ((DISTANCE_BASE[index] as u32) << VALUE_SHIFT) | DISTANCE_EXTRA[index] as u32;
            index += 1;
        }

        meaning
    }

    const fn precode_meaning() -> [u32; 19] {
        let mut meaning = [0u32; 19];
        let mut symbol = 0;
        while symbol < meaning.len() {
            meaning[symbol] = (symbol as u32) << VALUE_SHIFT;
            symbol += 1;
        }

        meaning
    }

    fn consumed_bits(entry: u32) -> u32 {
        entry & 63
    }

    fn code_bits(entry: u32) -> u32 {
        (entry >> CODE_BITS_SHIFT) & 15
    }

    fn table_value(entry: u32) -> usize {
        ((entry >> VALUE_SHIFT) & 0x7FFF) as usize
    }

    fn low_bits(buffer: u64, count: u32) -> u64 {
        buffer & ((1 << count) - 1)
    }

    fn value_with_extra(entry: u32, buffer: u64) -> usize {
        table_value(entry) + (low_bits(buffer, consumed_bits(entry)) >> code_bits(entry)) as usize
    }

    struct DecodeTable<const ENTRIES: usize> {
        entries: [u32; ENTRIES],
        root_bits: u32,
    }

    impl<const ENTRIES: usize> DecodeTable<ENTRIES> {
        fn new(root_bits: u32) -> Self {
            Self {
                entries: [SPECIAL; ENTRIES],
                root_bits,
            }
        }

        fn root_entry(&self, buffer: u64) -> u32 {
            self.entries[low_bits(buffer, self.root_bits) as usize & (ENTRIES - 1)]
        }

        fn subtable_entry(&self, pointer: u32, buffer: u64) -> u32 {
            let offset = low_bits(buffer, code_bits(pointer)) as usize;
            self.entries[(table_value(pointer) + offset) & (ENTRIES - 1)]
        }

        fn repeat_prefix(&mut self, from_bits: u32, to_bits: u32) {
            for bits in from_bits..to_bits {
                let size = 1 << bits;
                self.entries.copy_within(..size, size);
            }
        }

        fn load(&mut self, lengths: &[u8], meaning: &[u32]) -> Result<(), DeflateError> {
            let mut counts = [0u32; 16];
            for &length in lengths {
                counts[length as usize & 15] += 1;
            }

            counts[0] = 0;
            let mut unused = 1i32;
            for &count in &counts[1..] {
                unused = unused * 2 - count as i32;
                if unused < 0 {
                    return Err(DeflateError::InvalidCodeLengths);
                }
            }

            let root_size = 1usize << self.root_bits;
            if unused > 0 {
                let longest = counts.iter().rposition(|&count| count > 0);
                if longest > Some(1) {
                    return Err(DeflateError::InvalidCodeLengths);
                }

                self.entries[..root_size].fill(SPECIAL);
            }

            let mut next_code = [0u32; 16];
            let mut next_slot = [0usize; 16];
            for length in 1..15 {
                next_code[length + 1] = (next_code[length] + counts[length]) << 1;
                next_slot[length + 1] = next_slot[length] + counts[length] as usize;
            }

            let mut sorted = [(0u16, 0u16, 0u8); 288];
            let mut used = 0;
            for (symbol, &length) in lengths.iter().enumerate() {
                let length_index = length as usize & 15;
                if length_index == 0 {
                    continue;
                }

                let code = next_code[length_index] as u16;
                let reversed = code.reverse_bits() >> (16 - length_index);
                sorted[next_slot[length_index]] = (symbol as u16, reversed, length);
                next_code[length_index] += 1;
                next_slot[length_index] += 1;
                used += 1;
            }

            let split = sorted[..used].partition_point(|code| u32::from(code.2) <= self.root_bits);
            let (short_codes, long_codes) = sorted[..used].split_at(split);
            let mut covered_bits = 0;
            for &(symbol, reversed, length) in short_codes {
                let length = u32::from(length);
                self.repeat_prefix(covered_bits, length);
                covered_bits = length;
                self.entries[usize::from(reversed)] =
                    meaning[symbol as usize] + (length << CODE_BITS_SHIFT) + length;
            }

            self.repeat_prefix(covered_bits, self.root_bits);

            let mut free_start = root_size;
            let mut open_prefix = usize::MAX;
            let mut subtable_start = 0;
            let mut subtable_bits = 0;
            for &(symbol, reversed, length) in long_codes.iter().rev() {
                let length = u32::from(length);
                let reversed = usize::from(reversed);
                let prefix = reversed & (root_size - 1);
                if prefix != open_prefix {
                    open_prefix = prefix;
                    subtable_start = free_start;
                    subtable_bits = length - self.root_bits;
                    free_start += 1 << subtable_bits;
                    if free_start > ENTRIES {
                        return Err(DeflateError::InvalidCodeLengths);
                    }

                    self.entries[prefix] = SPECIAL
                        | SUBTABLE
                        | ((subtable_start as u32) << VALUE_SHIFT)
                        | (subtable_bits << CODE_BITS_SHIFT)
                        | self.root_bits;
                }

                let remaining = length - self.root_bits;
                let entry = meaning[symbol as usize] + (remaining << CODE_BITS_SHIFT) + remaining;
                let first = reversed >> self.root_bits;
                for offset in (first..1 << subtable_bits).step_by(1 << remaining) {
                    self.entries[subtable_start + offset] = entry;
                }
            }

            Ok(())
        }
    }

    struct BitReader<'a> {
        input: &'a [u8],
        position: usize,
        buffer: u64,
        available: u32,
    }

    impl<'a> BitReader<'a> {
        fn refill(&mut self) {
            while self.available < 56 && self.position < self.input.len() {
                self.buffer |= u64::from(self.input[self.position]) << self.available;
                self.position += 1;
                self.available += 8;
            }
        }

        fn consume(&mut self, count: u32) -> Result<(), DeflateError> {
            if count > self.available {
                return Err(DeflateError::Truncated);
            }

            self.buffer >>= count;
            self.available -= count;
            Ok(())
        }

        fn take(&mut self, count: u32) -> Result<usize, DeflateError> {
            self.refill();
            let value = low_bits(self.buffer, count);
            self.consume(count)?;
            Ok(value as usize)
        }

        fn take_entry<const ENTRIES: usize>(
            &mut self,
            table: &DecodeTable<ENTRIES>,
        ) -> Result<(u32, usize), DeflateError> {
            self.refill();
            let mut entry = table.root_entry(self.buffer);
            if entry & SUBTABLE != 0 {
                self.consume(table.root_bits)?;
                entry = table.subtable_entry(entry, self.buffer);
            }

            let value = value_with_extra(entry, self.buffer);
            self.consume(consumed_bits(entry))?;
            Ok((entry, value))
        }

        fn align_to_byte(&mut self) {
            self.position -= (self.available / 8) as usize;
            self.buffer = 0;
            self.available = 0;
        }

        fn take_bytes(&mut self, count: usize) -> Result<&'a [u8], DeflateError> {
            let bytes = self.input[self.position..]
                .get(..count)
                .ok_or(DeflateError::Truncated)?;
            self.position += count;
            Ok(bytes)
        }
    }

    struct Decoder<'a> {
        reader: BitReader<'a>,
        output: Vec<u8>,
        written: usize,
        litlen: DecodeTable<LITLEN_ENTRIES>,
        distance: DecodeTable<DISTANCE_ENTRIES>,
        fixed_loaded: bool,
    }

    pub fn decompress(input: &[u8], raw_len: usize) -> Result<Vec<u8>, DeflateError> {
        if raw_len / MAX_EXPANSION > input.len() {
            return Err(DeflateError::LengthMismatch);
        }

        let mut decoder = Decoder {
            reader: BitReader {
                input,
                position: 0,
                buffer: 0,
                available: 0,
            },
            output: vec![0; raw_len],
            written: 0,
            litlen: DecodeTable::new(LITLEN_ROOT_BITS),
            distance: DecodeTable::new(DISTANCE_ROOT_BITS),
            fixed_loaded: false,
        };
        while !decoder.read_block()? {}

        decoder.reader.align_to_byte();
        if decoder.reader.position != input.len() {
            return Err(DeflateError::TrailingData);
        }

        if decoder.written != raw_len {
            return Err(DeflateError::LengthMismatch);
        }

        Ok(decoder.output)
    }

    impl Decoder<'_> {
        fn read_block(&mut self) -> Result<bool, DeflateError> {
            let is_final = self.reader.take(1)? == 1;
            match self.reader.take(2)? {
                0 => self.read_stored()?,
                1 => {
                    self.load_fixed_codes()?;
                    self.read_symbols()?;
                }
                2 => {
                    self.load_dynamic_codes()?;
                    self.read_symbols()?;
                }
                _ => return Err(DeflateError::InvalidBlockType),
            }

            Ok(is_final)
        }

        fn read_stored(&mut self) -> Result<(), DeflateError> {
            self.reader.align_to_byte();
            let header = self.reader.take_bytes(4)?;
            let length = u16::from_le_bytes([header[0], header[1]]);
            let complement = u16::from_le_bytes([header[2], header[3]]);
            if length != !complement {
                return Err(DeflateError::InvalidStoredLength);
            }

            let bytes = self.reader.take_bytes(length as usize)?;
            self.output[self.written..]
                .get_mut(..bytes.len())
                .ok_or(DeflateError::LengthMismatch)?
                .copy_from_slice(bytes);
            self.written += bytes.len();
            Ok(())
        }

        fn load_fixed_codes(&mut self) -> Result<(), DeflateError> {
            if self.fixed_loaded {
                return Ok(());
            }

            self.litlen.load(&FIXED_LITLEN_LENGTHS, &LITLEN_MEANING)?;
            self.distance
                .load(&FIXED_DISTANCE_LENGTHS, &DISTANCE_MEANING)?;
            self.fixed_loaded = true;
            Ok(())
        }

        fn load_dynamic_codes(&mut self) -> Result<(), DeflateError> {
            self.fixed_loaded = false;
            let litlen_count = self.reader.take(5)? + 257;
            let distance_count = self.reader.take(5)? + 1;
            let precode_count = self.reader.take(4)? + 4;
            if litlen_count > LITLEN_SYMBOLS || distance_count > DISTANCE_SYMBOLS {
                return Err(DeflateError::InvalidCodeLengths);
            }

            let mut precode_lengths = [0u8; 19];
            for &symbol in &CODE_LENGTH_ORDER[..precode_count] {
                precode_lengths[symbol] = self.reader.take(3)? as u8;
            }

            let mut precode = DecodeTable::<PRECODE_ENTRIES>::new(PRECODE_ROOT_BITS);
            precode.load(&precode_lengths, &PRECODE_MEANING)?;

            let mut lengths = [0u8; LITLEN_SYMBOLS + DISTANCE_SYMBOLS];
            let total = litlen_count + distance_count;
            let mut filled = 0;
            while filled < total {
                let (entry, symbol) = self.reader.take_entry(&precode)?;
                if entry & SPECIAL != 0 {
                    return Err(DeflateError::InvalidSymbol);
                }

                let (value, repeat) = match symbol as u8 {
                    REPEAT_PREVIOUS => {
                        let previous = filled
                            .checked_sub(1)
                            .ok_or(DeflateError::InvalidCodeLengths)?;
                        (lengths[previous], 3 + self.reader.take(2)?)
                    }
                    REPEAT_ZERO_SHORT => (0, 3 + self.reader.take(3)?),
                    REPEAT_ZERO_LONG => (0, 11 + self.reader.take(7)?),
                    length => (length, 1),
                };
                if repeat > total - filled {
                    return Err(DeflateError::InvalidCodeLengths);
                }

                lengths[filled..filled + repeat].fill(value);
                filled += repeat;
            }

            if lengths[END_OF_BLOCK] == 0 {
                return Err(DeflateError::InvalidCodeLengths);
            }

            self.litlen
                .load(&lengths[..litlen_count], &LITLEN_MEANING)?;
            self.distance
                .load(&lengths[litlen_count..total], &DISTANCE_MEANING)
        }

        fn read_symbols(&mut self) -> Result<(), DeflateError> {
            loop {
                if self.read_symbols_fast()? {
                    return Ok(());
                }

                let (entry, value) = self.reader.take_entry(&self.litlen)?;
                if entry & LITERAL != 0 {
                    let slot = self
                        .output
                        .get_mut(self.written)
                        .ok_or(DeflateError::LengthMismatch)?;
                    *slot = value as u8;
                    self.written += 1;
                    continue;
                }

                if entry & END != 0 {
                    return Ok(());
                }

                if entry & SPECIAL != 0 {
                    return Err(DeflateError::InvalidSymbol);
                }

                let (distance_entry, distance) = self.reader.take_entry(&self.distance)?;
                if distance_entry & SPECIAL != 0 {
                    return Err(DeflateError::InvalidSymbol);
                }

                if distance > self.written {
                    return Err(DeflateError::InvalidDistance);
                }

                if value > self.output.len() - self.written {
                    return Err(DeflateError::LengthMismatch);
                }

                copy_match_exactly(&mut self.output, self.written, distance, value);
                self.written += value;
            }
        }

        fn read_symbols_fast(&mut self) -> Result<bool, DeflateError> {
            let input = self.reader.input;
            let output = self.output.as_mut_slice();
            let mut position = self.reader.position;
            let mut buffer = self.reader.buffer;
            let mut available = self.reader.available;
            let mut written = self.written;
            let mut reached_end = false;

            macro_rules! refill {
                () => {
                    if let Some(bytes) = input[position..].first_chunk::<8>() {
                        buffer |= u64::from_le_bytes(*bytes) << available;
                        position += ((63 - available) >> 3) as usize;
                        available |= 56;
                    }
                };
            }
            macro_rules! consume {
                ($entry:expr) => {
                    let count = consumed_bits($entry);
                    buffer >>= count;
                    available -= count;
                };
            }
            macro_rules! write_literal {
                ($entry:expr) => {
                    consume!($entry);
                    output[written] = ($entry >> VALUE_SHIFT) as u8;
                    written += 1;
                };
            }

            while input.len() - position >= INPUT_MARGIN && output.len() - written >= OUTPUT_MARGIN
            {
                refill!();
                let mut entry = self.litlen.entries[low_bits(buffer, LITLEN_ROOT_BITS) as usize];
                if entry & LITERAL != 0 {
                    write_literal!(entry);
                    entry = self.litlen.entries[low_bits(buffer, LITLEN_ROOT_BITS) as usize];
                    if entry & LITERAL != 0 {
                        write_literal!(entry);
                        entry = self.litlen.entries[low_bits(buffer, LITLEN_ROOT_BITS) as usize];
                        if entry & LITERAL != 0 {
                            write_literal!(entry);
                            continue;
                        }
                    }

                    refill!();
                }

                if entry & SPECIAL != 0 {
                    if entry & SUBTABLE != 0 {
                        consume!(entry);
                        entry = self.litlen.subtable_entry(entry, buffer);
                        if entry & LITERAL != 0 {
                            write_literal!(entry);
                            continue;
                        }
                    }

                    if entry & END != 0 {
                        consume!(entry);
                        reached_end = true;
                        break;
                    }

                    if entry & SPECIAL != 0 {
                        return Err(DeflateError::InvalidSymbol);
                    }
                }

                let length = value_with_extra(entry, buffer);
                consume!(entry);
                let mut distance_entry =
                    self.distance.entries[low_bits(buffer, DISTANCE_ROOT_BITS) as usize];
                if distance_entry & SPECIAL != 0 {
                    if distance_entry & SUBTABLE != 0 {
                        consume!(distance_entry);
                        distance_entry = self.distance.subtable_entry(distance_entry, buffer);
                    }

                    if distance_entry & SPECIAL != 0 {
                        return Err(DeflateError::InvalidSymbol);
                    }
                }

                let distance = value_with_extra(distance_entry, buffer);
                consume!(distance_entry);
                if distance > written {
                    return Err(DeflateError::InvalidDistance);
                }

                let room = output.len() - written;
                if room >= length + COPY_STEP {
                    copy_match(output, written, distance, length);
                } else if room >= length {
                    copy_match_exactly(output, written, distance, length);
                } else {
                    return Err(DeflateError::LengthMismatch);
                }

                written += length;
            }

            self.reader.position = position;
            self.reader.buffer = buffer;
            self.reader.available = available;
            self.written = written;
            Ok(reached_end)
        }
    }

    fn copy_match_exactly(output: &mut [u8], written: usize, distance: usize, length: usize) {
        for target in written..written + length {
            output[target] = output[target - distance];
        }
    }

    fn copy_match(output: &mut [u8], written: usize, distance: usize, length: usize) {
        let end = written + length;
        let mut target = written;
        let mut stride = distance;
        if distance < COPY_STEP {
            if distance == 1 {
                let byte = output[written - 1];
                output[written..end].fill(byte);
                return;
            }

            while target < written + COPY_STEP {
                output[target] = output[target - distance];
                target += 1;
            }

            stride = distance * COPY_STEP.div_ceil(distance);
        }

        while target < end {
            let source = target - stride;
            output.copy_within(source..source + COPY_STEP, target);
            target += COPY_STEP;
        }
    }
}

mod encoder {
    use super::*;

    const PART_LIMIT: usize = 1 << 30;
    const LITLEN_LIMIT: u32 = 14;
    const DISTANCE_LIMIT: u32 = 15;
    const PRECODE_LIMIT: u32 = 7;
    const DISTANCE_OFFSET: usize = 288;
    const HISTOGRAM_SIZE: usize = DISTANCE_OFFSET + DISTANCE_SYMBOLS;
    const SEGMENT_SYMBOLS: usize = 4096;
    const MAX_BLOCK_RUNS: usize = 1 << 18;
    const SPLIT_COST_BITS: f32 = 500.0;
    const EMPTY_BIAS: usize = WINDOW + 1;
    const HASH_MULTIPLIER: u32 = 0x9E37_79B1;
    const MIN_HASH_BITS: u32 = 8;
    const MAX_HASH_BITS: u32 = 15;
    const MAX_SHORT_HASH_BITS: u32 = 12;
    const SHORT_MATCH_MAX_DISTANCE: usize = 4096;
    const FIRST_DEPTH: usize = 8;
    const LAZY_DEPTH: usize = 4;
    const LAZY_LENGTH_LIMIT: usize = 32;
    const SEARCH_LENGTH_LIMIT: usize = 128;
    const LAZY_MARGIN_BITS: f32 = 2.0;
    const MATCH_OVERHEAD_BITS: f32 = 10.0;
    const ACCELERATION_SHIFT: u32 = 8;
    const MAX_STEP: usize = 16;
    const LITERAL_SAMPLES: usize = 2048;
    const MIN_LITERAL_BITS: f32 = 2.0;
    const DYNAMIC_HEADER_FLOOR_BITS: f32 = 250.0;
    const PACKED_COUNT_SHIFT: u32 = 24;

    pub fn compress(input: &[u8]) -> Vec<u8> {
        compress_in_parts(input, PART_LIMIT)
    }

    pub(super) fn compress_in_parts(input: &[u8], part_limit: usize) -> Vec<u8> {
        let mut writer = BitWriter::default();
        if input.is_empty() {
            write_block(&mut writer, input, &mut Block::default(), true);
        }

        let mut parts = input.chunks(part_limit).peekable();
        while let Some(part) = parts.next() {
            compress_part(part, parts.peek().is_none(), &mut writer);
        }

        writer.finish()
    }

    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        position: usize,
        buffer: u64,
        used: u32,
    }

    impl BitWriter {
        fn reserve_bits(&mut self, bits: usize) {
            self.bytes.resize(self.position + bits / 8 + 16, 0);
        }

        fn put(&mut self, bits: u64, count: u32) {
            self.buffer |= bits << self.used;
            self.used += count;
        }

        fn put_packed(&mut self, packed: u32) {
            let bits = packed & ((1 << PACKED_COUNT_SHIFT) - 1);
            self.put(u64::from(bits), packed >> PACKED_COUNT_SHIFT);
        }

        fn flush(&mut self) {
            self.bytes[self.position..self.position + 8]
                .copy_from_slice(&self.buffer.to_le_bytes());
            self.position += (self.used >> 3) as usize;
            self.buffer >>= self.used & !7;
            self.used &= 7;
        }

        fn align_to_byte(&mut self) {
            self.used = self.used.next_multiple_of(8);
            self.flush();
        }

        fn put_bytes(&mut self, bytes: &[u8]) {
            self.bytes[self.position..self.position + bytes.len()].copy_from_slice(bytes);
            self.position += bytes.len();
        }

        fn finish(mut self) -> Vec<u8> {
            self.align_to_byte();
            self.bytes.truncate(self.position);
            self.bytes
        }
    }

    #[derive(Clone, Copy)]
    struct Run {
        literals: u32,
        length: u16,
        distance: u16,
    }

    struct Block {
        start: usize,
        end: usize,
        runs: Vec<Run>,
        histogram: [u32; HISTOGRAM_SIZE],
        entropy_bits: f32,
    }

    impl Default for Block {
        fn default() -> Self {
            Self {
                start: 0,
                end: 0,
                runs: Vec::new(),
                histogram: [0; HISTOGRAM_SIZE],
                entropy_bits: 0.0,
            }
        }
    }

    impl Block {
        fn measure(&mut self, input: &[u8]) {
            let mut position = self.start;
            for run in &self.runs {
                let literals = &input[position..position + run.literals as usize];
                count_literals(literals, &mut self.histogram);
                position += literals.len() + run.length as usize;
                if run.length > 0 {
                    let length_index = LENGTH_INDEX[run.length as usize] as usize;
                    let (distance_symbol, _, _) = distance_parts(run.distance);
                    self.histogram[FIRST_LENGTH_SYMBOL + length_index] += 1;
                    self.histogram[DISTANCE_OFFSET + distance_symbol] += 1;
                }
            }

            self.end = position;
            self.entropy_bits = histogram_entropy(&self.histogram);
        }

        fn try_merge(&mut self, next: &Block) -> bool {
            if self.runs.is_empty() || self.runs.len() + next.runs.len() > MAX_BLOCK_RUNS {
                return false;
            }

            let mut merged = self.histogram;
            for (count, added) in merged.iter_mut().zip(&next.histogram) {
                *count += added;
            }

            let merged_entropy = histogram_entropy(&merged);
            if merged_entropy > self.entropy_bits + next.entropy_bits + SPLIT_COST_BITS {
                return false;
            }

            self.runs.extend_from_slice(&next.runs);
            self.histogram = merged;
            self.entropy_bits = merged_entropy;
            self.end = next.end;
            true
        }

        fn restart(&mut self, start: usize) {
            self.start = start;
            self.end = start;
            self.runs.clear();
            self.histogram = [0; HISTOGRAM_SIZE];
            self.entropy_bits = 0.0;
        }
    }

    fn count_literals(literals: &[u8], histogram: &mut [u32; HISTOGRAM_SIZE]) {
        let (quads, tail) = literals.as_chunks::<4>();
        if quads.len() < 256 {
            for &byte in literals {
                histogram[byte as usize] += 1;
            }

            return;
        }

        let mut lanes = [[0u32; 256]; 4];
        for quad in quads {
            for (lane, &byte) in lanes.iter_mut().zip(quad) {
                lane[byte as usize] += 1;
            }
        }

        for &byte in tail {
            lanes[0][byte as usize] += 1;
        }

        for lane in &lanes {
            for (count, added) in histogram.iter_mut().zip(lane) {
                *count += added;
            }
        }
    }

    fn weighted_log(count: u32) -> f32 {
        if count == 0 {
            return 0.0;
        }

        let weight = count as f32;
        weight * weight.log2()
    }

    fn entropy(counts: &[u32]) -> f32 {
        let total = counts.iter().sum();
        weighted_log(total) - counts.iter().map(|&count| weighted_log(count)).sum::<f32>()
    }

    fn histogram_entropy(histogram: &[u32; HISTOGRAM_SIZE]) -> f32 {
        let (litlen, distance) = histogram.split_at(DISTANCE_OFFSET);
        entropy(litlen) + entropy(distance)
    }

    fn distance_parts(distance: u16) -> (usize, u32, u64) {
        let offset = u32::from(distance) - 1;
        if offset < 4 {
            return (offset as usize, 0, 0);
        }

        let extra_bits = offset.ilog2() - 1;
        let symbol = 2 * (extra_bits + 1) + ((offset >> extra_bits) & 1);
        let extra = offset & ((1 << extra_bits) - 1);
        (symbol as usize, extra_bits, u64::from(extra))
    }

    #[derive(Clone, Copy)]
    struct Match {
        length: usize,
        distance: usize,
    }

    struct Valuation {
        literal_bits: f32,
    }

    impl Valuation {
        fn sample(input: &[u8]) -> Self {
            let stride = input.len().div_ceil(LITERAL_SAMPLES) | 1;
            let mut counts = [0u32; 256];
            for &byte in input.iter().step_by(stride) {
                counts[byte as usize] += 1;
            }

            let sample_count = input.len().div_ceil(stride).max(1);
            Self {
                literal_bits: (entropy(&counts) / sample_count as f32).max(MIN_LITERAL_BITS),
            }
        }

        fn saved_bits(&self, found: Match) -> f32 {
            let distance_bits = found.distance.ilog2() as f32;
            found.length as f32 * self.literal_bits - distance_bits - MATCH_OVERHEAD_BITS
        }
    }

    struct MatchFinder<'a> {
        input: &'a [u8],
        heads: Vec<u32>,
        short_heads: Vec<u32>,
        previous: Vec<u16>,
        hash_shift: u32,
        short_hash_shift: u32,
        indexed: usize,
    }

    impl<'a> MatchFinder<'a> {
        fn new(input: &'a [u8]) -> Self {
            let wanted_bits = input.len().max(1).ilog2() + 1;
            let hash_bits = wanted_bits.clamp(MIN_HASH_BITS, MAX_HASH_BITS);
            let short_hash_bits = wanted_bits.clamp(MIN_HASH_BITS, MAX_SHORT_HASH_BITS);
            Self {
                input,
                heads: vec![0; 1 << hash_bits],
                short_heads: vec![0; 1 << short_hash_bits],
                previous: vec![0; input.len().next_power_of_two().min(WINDOW)],
                hash_shift: 32 - hash_bits,
                short_hash_shift: 32 - short_hash_bits,
                indexed: 0,
            }
        }

        fn index(&mut self, position: usize, word: u32) -> (usize, usize) {
            let stamp = (position + EMPTY_BIAS) as u32;
            let hash = word.wrapping_mul(HASH_MULTIPLIER) >> self.hash_shift;
            let short_hash = (word << 8).wrapping_mul(HASH_MULTIPLIER) >> self.short_hash_shift;
            let head = std::mem::replace(&mut self.heads[hash as usize], stamp);
            let short_head = std::mem::replace(&mut self.short_heads[short_hash as usize], stamp);
            let distance = (stamp - head) as usize;
            let slot = position & (self.previous.len() - 1);
            self.previous[slot] = distance.min(u16::MAX as usize) as u16;
            (distance, (stamp - short_head) as usize)
        }

        fn index_until(&mut self, end: usize) {
            let input = self.input;
            let limit = end.min(input.len().saturating_sub(MIN_MATCH));
            if self.indexed < limit {
                let start = self.indexed;
                for (offset, bytes) in input[start..limit + MIN_MATCH].windows(4).enumerate() {
                    let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    self.index(start + offset, word);
                }
            }

            self.indexed = end;
        }

        fn find(&mut self, position: usize, beat: usize, depth: usize) -> Option<Match> {
            let current = &self.input[position..];
            let word = u32::from_le_bytes(*current.first_chunk::<4>()?);
            let (mut distance, short_distance) = self.index(position, word);
            self.indexed = position + 1;
            let max_length = current.len().min(MAX_MATCH);
            let mut best = Match {
                length: beat,
                distance: 0,
            };
            if beat < MIN_MATCH && short_distance <= SHORT_MATCH_MAX_DISTANCE {
                let candidate = &self.input[position - short_distance..];
                if candidate[..MIN_MATCH] == current[..MIN_MATCH] {
                    best = Match {
                        length: MIN_MATCH,
                        distance: short_distance,
                    };
                }
            }

            for _ in 0..depth {
                if distance > WINDOW || best.length >= max_length {
                    break;
                }

                let candidate_position = position - distance;
                let candidate = &self.input[candidate_position..];
                if candidate[best.length] == current[best.length]
                    && candidate.first_chunk::<4>() == current.first_chunk::<4>()
                {
                    let length = common_length(candidate, &current[..max_length]);
                    if length > best.length {
                        best = Match { length, distance };
                        if length >= SEARCH_LENGTH_LIMIT {
                            break;
                        }
                    }
                }

                let slot = candidate_position & (self.previous.len() - 1);
                distance += self.previous[slot] as usize;
            }

            (best.distance > 0).then_some(best)
        }
    }

    fn common_length(candidate: &[u8], current: &[u8]) -> usize {
        let mut length = 0;
        let candidate = &candidate[..current.len()];
        let words = candidate.as_chunks::<8>().0.iter();
        for (left, right) in words.zip(current.as_chunks::<8>().0) {
            let difference = u64::from_le_bytes(*left) ^ u64::from_le_bytes(*right);
            if difference != 0 {
                return length + (difference.trailing_zeros() >> 3) as usize;
            }

            length += 8;
        }

        while length < current.len() && candidate[length] == current[length] {
            length += 1;
        }

        length
    }

    fn compress_part(input: &[u8], is_last: bool, writer: &mut BitWriter) {
        let valuation = Valuation::sample(input);
        let mut finder = MatchFinder::new(input);
        let mut block = Block::default();
        let mut segment = Block::default();
        let mut segment_symbols = 0;
        let mut literal_start = 0;
        let mut last_match_end = 0;
        let mut position = 0;

        loop {
            let scanning = input.len() - position >= 4;
            if !scanning || segment_symbols + position - literal_start >= SEGMENT_SYMBOLS {
                let segment_end = if scanning { position } else { input.len() };
                if segment_end > literal_start {
                    segment.runs.push(Run {
                        literals: (segment_end - literal_start) as u32,
                        length: 0,
                        distance: 0,
                    });
                }

                segment.measure(input);
                if !block.try_merge(&segment) {
                    write_block(writer, input, &mut block, false);
                    std::mem::swap(&mut block, &mut segment);
                }

                if !scanning {
                    break;
                }

                segment.restart(segment_end);
                segment_symbols = 0;
                literal_start = segment_end;
            }

            let found = finder
                .find(position, MIN_MATCH - 1, FIRST_DEPTH)
                .filter(|&found| valuation.saved_bits(found) > 0.0);
            let Some(mut chosen) = found else {
                let misses = position - last_match_end;
                let step = (1 + (misses >> ACCELERATION_SHIFT)).min(MAX_STEP);
                position = (position + step).min(input.len());
                continue;
            };
            while chosen.length < LAZY_LENGTH_LIMIT {
                let Some(next) = finder.find(position + 1, chosen.length, LAZY_DEPTH) else {
                    break;
                };
                if valuation.saved_bits(next) <= valuation.saved_bits(chosen) + LAZY_MARGIN_BITS {
                    break;
                }

                chosen = next;
                position += 1;
            }

            segment.runs.push(Run {
                literals: (position - literal_start) as u32,
                length: chosen.length as u16,
                distance: chosen.distance as u16,
            });
            segment_symbols += position - literal_start + 1;
            position += chosen.length;
            finder.index_until(position);
            literal_start = position;
            last_match_end = position;
        }

        write_block(writer, input, &mut block, is_last);
    }

    struct PrefixCode<const SYMBOLS: usize> {
        lengths: [u8; SYMBOLS],
        codes: [u16; SYMBOLS],
    }

    impl<const SYMBOLS: usize> PrefixCode<SYMBOLS> {
        fn from_counts(counts: &[u32], limit: u32) -> Self {
            let mut lengths = [0u8; SYMBOLS];
            assign_lengths(counts, limit, &mut lengths);
            Self::from_lengths(lengths)
        }

        fn from_lengths(lengths: [u8; SYMBOLS]) -> Self {
            let mut counts = [0u32; 16];
            for &length in &lengths {
                counts[length as usize] += 1;
            }

            let mut next_code = [0u32; 16];
            for length in 1..15 {
                next_code[length + 1] = (next_code[length] + counts[length]) << 1;
            }

            let mut codes = [0u16; SYMBOLS];
            for (code, &length) in codes.iter_mut().zip(&lengths) {
                if length > 0 {
                    *code = (next_code[length as usize] as u16).reverse_bits() >> (16 - length);
                    next_code[length as usize] += 1;
                }
            }

            Self { lengths, codes }
        }
    }

    fn coded_bits(lengths: &[u8], counts: &[u32]) -> usize {
        lengths
            .iter()
            .zip(counts)
            .map(|(&length, &count)| length as usize * count as usize)
            .sum()
    }

    fn assign_lengths(counts: &[u32], limit: u32, lengths: &mut [u8]) {
        let mut leaves = [0u64; 288];
        let mut used = 0;
        for (symbol, &count) in counts.iter().enumerate() {
            if count > 0 {
                leaves[used] = (u64::from(count) << 16) | symbol as u64;
                used += 1;
            }
        }

        if used < 2 {
            let only_symbol = (leaves[0] & 0xFFFF) as usize;
            lengths[only_symbol] = 1;
            lengths[usize::from(only_symbol == 0)] = 1;
            return;
        }

        let leaves = &mut leaves[..used];
        leaves.sort_unstable();

        let mut weights = [0u64; 576];
        let mut parents = [0u16; 576];
        for (weight, leaf) in weights.iter_mut().zip(leaves.iter()) {
            *weight = leaf >> 16;
        }

        let root = 2 * used - 2;
        let mut next_leaf = 0;
        let mut next_inner = used;
        for node in used..=root {
            for _ in 0..2 {
                let takes_leaf = next_leaf < used
                    && (next_inner == node || weights[next_leaf] <= weights[next_inner]);
                let next = if takes_leaf {
                    &mut next_leaf
                } else {
                    &mut next_inner
                };
                weights[node] += weights[*next];
                parents[*next] = node as u16;
                *next += 1;
            }
        }

        let mut depths = [0u16; 576];
        let mut depth_counts = [0u32; 16];
        for node in (0..root).rev() {
            depths[node] = depths[parents[node] as usize] + 1;
            if node < used {
                depth_counts[u32::from(depths[node]).min(limit) as usize] += 1;
            }
        }

        let mut occupied: u32 = (1..=limit)
            .map(|depth| depth_counts[depth as usize] << (limit - depth))
            .sum();
        while occupied > 1 << limit {
            let shorter = (1..limit as usize)
                .rev()
                .find(|&depth| depth_counts[depth] > 0)
                .unwrap_or(1);
            depth_counts[shorter] -= 1;
            depth_counts[shorter + 1] += 2;
            depth_counts[limit as usize] -= 1;
            occupied -= 1;
        }

        let mut rarest_first = leaves.iter();
        for depth in (1..=limit).rev() {
            let leaf_count = depth_counts[depth as usize] as usize;
            for leaf in rarest_first.by_ref().take(leaf_count) {
                lengths[(leaf & 0xFFFF) as usize] = depth as u8;
            }
        }
    }

    struct CodeLengthToken {
        symbol: u8,
        extra: u8,
    }

    fn token_extra_bits(symbol: u8) -> u32 {
        match symbol {
            REPEAT_PREVIOUS => 2,
            REPEAT_ZERO_SHORT => 3,
            REPEAT_ZERO_LONG => 7,
            _ => 0,
        }
    }

    struct DynamicHeader {
        litlen_count: usize,
        distance_count: usize,
        precode_count: usize,
        precode: PrefixCode<19>,
        tokens: Vec<CodeLengthToken>,
        bits: usize,
    }

    impl DynamicHeader {
        fn new(litlen: &PrefixCode<288>, distance: &PrefixCode<32>) -> Self {
            let litlen_count = significant_len(&litlen.lengths, FIRST_LENGTH_SYMBOL);
            let distance_count = significant_len(&distance.lengths, 1);
            let total = litlen_count + distance_count;
            let mut lengths = [0u8; 320];
            lengths[..litlen_count].copy_from_slice(&litlen.lengths[..litlen_count]);
            lengths[litlen_count..total].copy_from_slice(&distance.lengths[..distance_count]);

            let mut tokens = Vec::with_capacity(total);
            for group in lengths[..total].chunk_by(|left, right| left == right) {
                push_length_group(&mut tokens, group[0], group.len());
            }

            let mut counts = [0u32; 19];
            let mut extra_bits = 0;
            for token in &tokens {
                counts[token.symbol as usize] += 1;
                extra_bits += token_extra_bits(token.symbol) as usize;
            }

            let precode = PrefixCode::from_counts(&counts, PRECODE_LIMIT);
            let precode_count = CODE_LENGTH_ORDER
                .iter()
                .rposition(|&symbol| precode.lengths[symbol] > 0)
                .map_or(4, |last| (last + 1).max(4));
            Self {
                litlen_count,
                distance_count,
                precode_count,
                bits: 14 + 3 * precode_count + coded_bits(&precode.lengths, &counts) + extra_bits,
                precode,
                tokens,
            }
        }

        fn write(&self, writer: &mut BitWriter) {
            writer.put((self.litlen_count - 257) as u64, 5);
            writer.put((self.distance_count - 1) as u64, 5);
            writer.put((self.precode_count - 4) as u64, 4);
            writer.flush();
            for &symbol in &CODE_LENGTH_ORDER[..self.precode_count] {
                writer.put(u64::from(self.precode.lengths[symbol]), 3);
                writer.flush();
            }

            for token in &self.tokens {
                let symbol = token.symbol as usize;
                let code_len = u32::from(self.precode.lengths[symbol]);
                writer.put(u64::from(self.precode.codes[symbol]), code_len);
                writer.put(u64::from(token.extra), token_extra_bits(token.symbol));
                writer.flush();
            }
        }
    }

    fn significant_len(lengths: &[u8], minimum: usize) -> usize {
        lengths
            .iter()
            .rposition(|&length| length > 0)
            .map_or(minimum, |last| (last + 1).max(minimum))
    }

    fn push_length_group(tokens: &mut Vec<CodeLengthToken>, length: u8, group_len: usize) {
        let single = || CodeLengthToken {
            symbol: length,
            extra: 0,
        };
        let mut remaining = group_len;
        if length > 0 {
            tokens.push(single());
            remaining -= 1;
        }

        while remaining >= 3 {
            let (symbol, shortest, longest) = if length > 0 {
                (REPEAT_PREVIOUS, 3, 6)
            } else if remaining <= 10 {
                (REPEAT_ZERO_SHORT, 3, 10)
            } else {
                (REPEAT_ZERO_LONG, 11, 138)
            };
            let repeated = remaining.min(longest);
            tokens.push(CodeLengthToken {
                symbol,
                extra: (repeated - shortest) as u8,
            });
            remaining -= repeated;
        }

        tokens.extend((0..remaining).map(|_| single()));
    }

    fn match_extra_bits(histogram: &[u32; HISTOGRAM_SIZE]) -> usize {
        let (litlen, distance) = histogram.split_at(DISTANCE_OFFSET);
        coded_bits(&LENGTH_EXTRA, &litlen[FIRST_LENGTH_SYMBOL..])
            + coded_bits(&DISTANCE_EXTRA, distance)
    }

    fn write_block(writer: &mut BitWriter, input: &[u8], block: &mut Block, is_final: bool) {
        let raw = &input[block.start..block.end];
        if raw.is_empty() && !is_final {
            return;
        }

        block.histogram[END_OF_BLOCK] = 1;
        let extra_bits = match_extra_bits(&block.histogram);
        let (litlen_counts, distance_counts) = block.histogram.split_at(DISTANCE_OFFSET);
        let stored_bits = raw.len() * 8 + raw.len().div_ceil(MAX_STORED) * STORED_HEADER_BITS;
        let fixed_bits = extra_bits
            + coded_bits(&FIXED_LITLEN_LENGTHS, litlen_counts)
            + coded_bits(&FIXED_DISTANCE_LENGTHS, distance_counts);
        let dynamic_floor = extra_bits as f32 + block.entropy_bits + DYNAMIC_HEADER_FLOOR_BITS;
        if !raw.is_empty() && stored_bits <= fixed_bits && stored_bits as f32 <= dynamic_floor {
            write_stored(writer, raw, is_final);
            return;
        }

        let litlen = PrefixCode::from_counts(litlen_counts, LITLEN_LIMIT);
        let distance = PrefixCode::from_counts(distance_counts, DISTANCE_LIMIT);
        let header = DynamicHeader::new(&litlen, &distance);
        let dynamic_bits = extra_bits
            + header.bits
            + coded_bits(&litlen.lengths, litlen_counts)
            + coded_bits(&distance.lengths, distance_counts);

        let coded_size = dynamic_bits.min(fixed_bits);
        if !raw.is_empty() && stored_bits <= coded_size {
            write_stored(writer, raw, is_final);
            return;
        }

        writer.reserve_bits(coded_size + 3);
        writer.put(u64::from(is_final), 1);
        if fixed_bits <= dynamic_bits {
            writer.put(1, 2);
            let litlen = PrefixCode::from_lengths(FIXED_LITLEN_LENGTHS);
            let distance = PrefixCode::from_lengths(FIXED_DISTANCE_LENGTHS);
            write_runs(writer, raw, &block.runs, &litlen, &distance);
        } else {
            writer.put(2, 2);
            header.write(writer);
            write_runs(writer, raw, &block.runs, &litlen, &distance);
        }
    }

    fn write_stored(writer: &mut BitWriter, raw: &[u8], is_final: bool) {
        writer.reserve_bits(raw.len() * 8 + (raw.len() / MAX_STORED + 1) * STORED_HEADER_BITS);
        let mut pieces = raw.chunks(MAX_STORED).peekable();
        while let Some(piece) = pieces.next() {
            writer.put(u64::from(is_final && pieces.peek().is_none()), 3);
            writer.align_to_byte();
            let length = piece.len() as u16;
            writer.put_bytes(&length.to_le_bytes());
            writer.put_bytes(&(!length).to_le_bytes());
            writer.put_bytes(piece);
        }
    }

    fn write_runs(
        writer: &mut BitWriter,
        raw: &[u8],
        runs: &[Run],
        litlen: &PrefixCode<288>,
        distance: &PrefixCode<32>,
    ) {
        let pack = |symbol: usize| {
            (u32::from(litlen.lengths[symbol]) << PACKED_COUNT_SHIFT)
                | u32::from(litlen.codes[symbol])
        };
        let literal_codes: [u32; 256] = std::array::from_fn(pack);
        let mut match_codes = [0u32; MAX_MATCH + 1];
        for (length, packed) in match_codes.iter_mut().enumerate().skip(MIN_MATCH) {
            let index = LENGTH_INDEX[length] as usize;
            let symbol = FIRST_LENGTH_SYMBOL + index;
            let extra = length as u32 - u32::from(LENGTH_BASE[index]);
            *packed = pack(symbol)
                + (u32::from(LENGTH_EXTRA[index]) << PACKED_COUNT_SHIFT)
                + (extra << litlen.lengths[symbol]);
        }

        writer.flush();
        let mut position = 0;
        for run in runs {
            let literals = &raw[position..position + run.literals as usize];
            let (quads, tail) = literals.as_chunks::<4>();
            for quad in quads {
                for &byte in quad {
                    writer.put_packed(literal_codes[byte as usize]);
                }

                writer.flush();
            }

            for &byte in tail {
                writer.put_packed(literal_codes[byte as usize]);
            }

            writer.flush();
            position += literals.len() + run.length as usize;
            if run.length == 0 {
                continue;
            }

            writer.put_packed(match_codes[run.length as usize]);
            let (symbol, extra_bits, extra) = distance_parts(run.distance);
            writer.put(
                u64::from(distance.codes[symbol]),
                u32::from(distance.lengths[symbol]),
            );
            writer.put(extra, extra_bits);
            writer.flush();
        }

        writer.put_packed(pack(END_OF_BLOCK));
        writer.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_join_into_one_stream() {
        let whole: Vec<u8> = (0..50_000u32)
            .flat_map(|index| format!("{} ", index.wrapping_mul(index) % 977).into_bytes())
            .collect();
        for part_limit in [1, 3, 1000, 65_535, 65_536, whole.len() - 1, whole.len()] {
            let input = &whole[..whole.len().min(part_limit * 2000)];
            let packed = encoder::compress_in_parts(input, part_limit);
            assert_eq!(
                decompress(&packed, input.len()).as_deref(),
                Ok(input),
                "part limit {part_limit}"
            );
        }
    }
}
