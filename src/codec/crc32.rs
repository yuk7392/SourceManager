const TABLE: [u32; 256] = build_table();

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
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

        table[index] = value;
        index += 1;
    }

    table
}

pub fn crc32(data: &[u8]) -> u32 {
    let remainder = data.iter().fold(u32::MAX, |crc, &byte| {
        TABLE[(crc as u8 ^ byte) as usize] ^ (crc >> 8)
    });
    !remainder
}
