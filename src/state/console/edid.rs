//! What a display says of itself: its EDID, a block of 128 bytes every
//! panel and monitor carries (and more after it, not read here).
//!
//! Three things are wanted of it: which display it is, so that what was
//! chosen for it is found again when it is plugged in another day; what to
//! call it; and nothing else, since the kernel reads its modes and its size.

/// A display as its EDID names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Edid {
    /// Its maker, in the three letters each is given ("DEL", "SAM").
    pub maker: String,
    pub product: u16,
    pub serial: u32,
    /// Its name and its serial number in words, where it has them: a
    /// monitor nearly always, a laptop's panel seldom.
    pub name: String,
    pub serial_text: String,
}

const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// `bytes` read as an EDID; none where they are not one.
pub(super) fn parse(bytes: &[u8]) -> Option<Edid> {
    let block = bytes.get(..128)?;
    if block[..8] != HEADER {
        return None;
    }
    let packed = u16::from_be_bytes([block[8], block[9]]);
    let letter = |shift: u16| {
        let n = (packed >> shift) as u8 & 0x1F;
        if (1..=26).contains(&n) { (b'A' + n - 1) as char } else { '?' }
    };
    let mut edid = Edid {
        maker: [letter(10), letter(5), letter(0)].iter().collect(),
        product: u16::from_le_bytes([block[10], block[11]]),
        serial: u32::from_le_bytes([block[12], block[13], block[14], block[15]]),
        ..Edid::default()
    };
    // Four descriptors of 18 bytes; one that is not a mode starts with
    // three zeros and says what it is in its fourth byte.
    for descriptor in block[54..126].chunks_exact(18) {
        if descriptor[..3] != [0, 0, 0] {
            continue;
        }
        match descriptor[3] {
            0xFC => edid.name = words(&descriptor[5..18]),
            0xFF => edid.serial_text = words(&descriptor[5..18]),
            _ => {}
        }
    }
    Some(edid)
}

/// A descriptor's text: up to its line feed, without what cannot be shown.
fn words(bytes: &[u8]) -> String {
    let text: String = bytes
        .iter()
        .take_while(|&&b| b != 0x0A && b != 0)
        .map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { ' ' })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Edid {
    /// Which display it is, for remembering what was chosen for it: the
    /// maker, the product and its serial number, in letters, digits and
    /// dashes.
    pub(super) fn key(&self) -> String {
        let serial = if self.serial_text.is_empty() {
            format!("{}", self.serial)
        } else {
            self.serial_text
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect()
        };
        format!("{}-{:04x}-{serial}", self.maker, self.product)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// An EDID as a monitor has it, its name and serial number in words
    /// where they are not empty.
    pub(in crate::state::console) fn made(maker: &str, product: u16, serial: u32, name: &str, text: &str) -> Vec<u8> {
        let mut block = vec![0u8; 128];
        block[..8].copy_from_slice(&HEADER);
        let packed = maker.bytes().fold(0u16, |all, b| all << 5 | u16::from(b - b'A' + 1));
        block[8..10].copy_from_slice(&packed.to_be_bytes());
        block[10..12].copy_from_slice(&product.to_le_bytes());
        block[12..16].copy_from_slice(&serial.to_le_bytes());
        // A mode first, as every one has.
        block[54] = 0x02;
        let mut write = |slot: usize, tag: u8, words: &str| {
            let at = 54 + slot * 18;
            block[at + 3] = tag;
            let mut text = [0x20u8; 13];
            text[..words.len()].copy_from_slice(words.as_bytes());
            if words.len() < 13 {
                text[words.len()] = 0x0A;
            }
            block[at + 5..at + 18].copy_from_slice(&text);
        };
        if !name.is_empty() {
            write(1, 0xFC, name);
        }
        if !text.is_empty() {
            write(2, 0xFF, text);
        }
        block
    }

    #[test]
    fn a_monitor_is_known_by_its_maker_product_and_serial() {
        let edid = parse(&made("DEL", 0xA0B1, 7, "DELL U2415", "7MT0167B")).unwrap();
        assert_eq!(edid.maker, "DEL");
        assert_eq!(edid.name, "DELL U2415");
        assert_eq!(edid.key(), "DEL-a0b1-7MT0167B");
    }

    #[test]
    fn a_panel_with_no_words_has_its_numbers() {
        let edid = parse(&made("SDC", 0x4852, 0, "", "")).unwrap();
        assert_eq!(edid.name, "");
        assert_eq!(edid.key(), "SDC-4852-0");
    }

    #[test]
    fn a_name_that_fills_its_place_has_no_line_feed() {
        assert_eq!(parse(&made("SAM", 1, 1, "ABCDEFGHIJKLM", "")).unwrap().name, "ABCDEFGHIJKLM");
    }

    #[test]
    fn what_is_not_an_edid_is_none() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[0; 128]), None);
        assert_eq!(parse(&made("DEL", 1, 1, "", "")[..100]), None);
    }
}
