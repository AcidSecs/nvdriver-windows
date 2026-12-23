//! Which memory an allocation asks for: the three selector words of the private data.
//! Bit 0 video memory, bits 1 and 3 system memory, bit 6 system memory of the program itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selectors {
    pub read: u8,
    pub write: u8,
    pub preferred: u8,
    pub explicit: u8,
}

impl Selectors {
    // 1418c7c9d and 1418c7e97 check the outer header, 1418d62d9
    // validates three full dwords before 1418ca132 reads the low bytes.
    pub fn decode(private: &[u8]) -> Option<Self> {
        if private.len() != 0x24a {
            return None;
        }
        let word = |i: usize| u32::from_le_bytes(private[i..i + 4].try_into().unwrap());
        if word(0) != nv_win_abi::wddm::NVL_ESC_SIGNATURE
            || word(4) >> 16 != 1
            || word(8) != 0x24a
            || word(12) == 0
        {
            return None;
        }
        let (read, write, preferred) = (word(0x72), word(0x76), word(0x7a));
        let combined = read | write | preferred;
        if combined & !0xeb != 0
            || !preferred.is_power_of_two()
            || (word(0x20) & 0x10000 != 0 && combined & 0x80 != 0)
        {
            return None;
        }
        Some(Self {
            read: read as u8,
            write: write as u8,
            preferred: preferred as u8,
            explicit: if word(0x1e6) == 5 { private[0x7e] } else { 0 },
        })
    }

    /// 1418d12a0..13da. In particular, (read=2, write=8) does
    /// not grant write access even though 8 folds to 2.
    pub fn fold(&mut self) {
        fn fold(s: u8) -> u8 {
            if s & 8 == 0 {
                s
            } else {
                (s & !8) | 2
            }
        }
        self.write = fold(self.write & self.read);
        self.read = fold(self.read);
        self.preferred = fold(self.preferred);
        if self.read == 0 && self.write == 0 {
            self.read = 2;
            self.write = 2;
        }
        if self.preferred == 0 {
            self.preferred = 2;
        }
    }

    pub fn force(&mut self, value: u8) {
        self.read = value;
        self.write = value;
        self.preferred = value;
    }
}
