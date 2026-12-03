// SPDX-License-Identifier: Apache-2.0
//! A copy of a PCB mask. Field offsets: IMS 15.5 Application Programming, "Specifying the
//! I/O PCB mask", Table 34 (page 208), and "Specifying the DB PCB mask", Table 35 (page
//! 212).

/// A PCB mask as the last call left it ([`crate::Program::pcb`]). Character fields are in
/// the program's character set; binary fields in its byte order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcb {
    bytes: Vec<u8>,
    io: bool,
    big_endian: bool,
}

impl Pcb {
    pub(crate) fn new(bytes: Vec<u8>, io: bool, big_endian: bool) -> Pcb {
        Pcb { bytes, io, big_endian }
    }

    /// The whole mask.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether this is the I/O PCB.
    pub fn is_io_pcb(&self) -> bool {
        self.io
    }

    /// Status code, bytes 11-12 of both masks (Tables 34 and 35, note 3).
    pub fn status(&self) -> [u8; 2] {
        [self.bytes[10], self.bytes[11]]
    }

    fn db(&self) -> &[u8] {
        assert!(!self.io, "the I/O PCB has no database fields");
        &self.bytes
    }

    fn fullword(&self, at: usize) -> u32 {
        let w: [u8; 4] = self.db()[at..at + 4].try_into().expect("4 bytes");
        if self.big_endian {
            u32::from_be_bytes(w)
        } else {
            u32::from_le_bytes(w)
        }
    }

    /// Database name, 8 bytes (Table 35 note 1). Panics on the I/O PCB.
    pub fn dbd_name(&self) -> &[u8] {
        &self.db()[0..8]
    }

    /// Segment level number, 2 numeric characters, right-justified (note 2).
    pub fn level(&self) -> &[u8] {
        &self.db()[8..10]
    }

    /// Processing options, 4 bytes (note 4).
    pub fn processing_options(&self) -> &[u8] {
        &self.db()[12..16]
    }

    /// Segment name, 8 bytes (note 6).
    pub fn segment_name(&self) -> &[u8] {
        &self.db()[20..28]
    }

    /// Length of the key feedback area: the fullword at offset 28 (note 7).
    pub fn key_feedback_len(&self) -> usize {
        self.fullword(28) as usize
    }

    /// Number of sensitive segments: the fullword at offset 32 (note 8).
    pub fn sensitive_segments(&self) -> u32 {
        self.fullword(32)
    }

    /// The key feedback area from offset 36, as long as its length field says (note 9).
    pub fn key_feedback(&self) -> &[u8] {
        let n = self.key_feedback_len().min(self.db().len().saturating_sub(36));
        &self.db()[36..36 + n]
    }
}
