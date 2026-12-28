use anyhow::{bail, Result};

pub fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn decode_array<const N: usize>(value: &str) -> Result<[u8; N]> {
    let digits = value.as_bytes();
    if digits.len() != N * 2 {
        bail!("expected {} hex characters", N * 2);
    }
    let mut out = [0; N];
    for (byte, [high, low]) in out.iter_mut().zip(digits.as_chunks().0) {
        *byte = nibble(*high)? << 4 | nibble(*low)?;
    }
    Ok(out)
}

fn nibble(digit: u8) -> Result<u8> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        _ => bail!("invalid hex"),
    }
}
