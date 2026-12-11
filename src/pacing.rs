//! Keeping live video live. When decode falls behind the stream (a slow frame,
//! a burst after a Wi-Fi stall), queued access units turn into lag that never
//! goes away on its own. [`LagGuard`] drops video once too much is queued and
//! resumes at the next key frame, so the picture jumps back to live instead.

/// NAL unit types in an Annex-B H.264 access unit, in order.
pub fn nal_types(au: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i + 3 < au.len() {
            // A start code is 00 00 01 (a 4-byte 00 00 00 01 ends the same way).
            if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
                let t = au[i + 3] & 0x1F;
                i += 4;
                return Some(t);
            }
            i += 1;
        }
        None
    })
}

const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;

pub struct LagGuard {
    max_backlog: usize,
    skipping: bool,
    pub dropped: u64,
}

impl LagGuard {
    /// `max_backlog`: access units allowed to wait for decode before dropping.
    pub fn new(max_backlog: usize) -> Self {
        Self { max_backlog: max_backlog.max(1), skipping: false, dropped: 0 }
    }

    /// Should `au` be passed on to the decoder, with `backlog` units already
    /// waiting? Parameter sets always pass; once dropping starts, everything up
    /// to the next IDR is dropped too, since those frames reference lost ones.
    pub fn admit(&mut self, au: &[u8], backlog: usize) -> bool {
        let mut idr = false;
        for t in nal_types(au) {
            match t {
                NAL_SPS | NAL_PPS => return true,
                NAL_IDR => idr = true,
                _ => {}
            }
        }
        if idr {
            self.skipping = false;
            return true;
        }
        if self.skipping || backlog >= self.max_backlog {
            self.skipping = true;
            self.dropped += 1;
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS_PPS: &[u8] = &[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3];
    const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 9, 9];
    const P: &[u8] = &[0, 0, 1, 0x41, 9, 9];

    #[test]
    fn finds_every_nal_type() {
        assert_eq!(nal_types(SPS_PPS).collect::<Vec<_>>(), vec![7, 8]);
        assert_eq!(nal_types(P).collect::<Vec<_>>(), vec![1]);
        assert_eq!(nal_types(&[1, 2, 3]).count(), 0);
    }

    #[test]
    fn passes_everything_while_keeping_up() {
        let mut g = LagGuard::new(4);
        assert!(g.admit(IDR, 0));
        assert!(g.admit(P, 3));
        assert_eq!(g.dropped, 0);
    }

    #[test]
    fn drops_until_the_next_key_frame() {
        let mut g = LagGuard::new(4);
        assert!(!g.admit(P, 4));
        // Backlog gone, but these P frames still reference a dropped one.
        assert!(!g.admit(P, 0));
        assert!(g.admit(SPS_PPS, 0));
        assert!(!g.admit(P, 0));
        assert!(g.admit(IDR, 0));
        assert!(g.admit(P, 0));
        assert_eq!(g.dropped, 3);
    }
}
