const STEP: usize = 8;

static TABLES: [[u32; 256]; STEP] = build_tables();

const fn build_tables() -> [[u32; 256]; STEP] {
    let mut tables = [[0u32; 256]; STEP];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }

        tables[0][index] = value;
        index += 1;
    }

    let mut distance = 1;
    while distance < STEP {
        let mut index = 0;
        while index < 256 {
            let nearer = tables[distance - 1][index];
            tables[distance][index] = tables[0][(nearer & 0xFF) as usize] ^ (nearer >> 8);
            index += 1;
        }

        distance += 1;
    }

    tables
}

pub fn crc32(data: &[u8]) -> u32 {
    let (steps, rest) = data.as_chunks::<STEP>();
    let mut crc = u32::MAX;
    for step in steps {
        let mixed = u64::from_le_bytes(*step) ^ crc as u64;
        crc = mixed
            .to_le_bytes()
            .iter()
            .zip(TABLES.iter().rev())
            .fold(0, |sum, (&byte, table)| sum ^ table[byte as usize]);
    }

    for &byte in rest {
        crc = TABLES[0][(crc as u8 ^ byte) as usize] ^ (crc >> 8);
    }

    !crc
}
