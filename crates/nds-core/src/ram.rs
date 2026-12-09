//! The RAM the ARM7 sees: the main memory it shares with the ARM9, the shared work RAM and
//! its own.

use std::sync::Arc;

const PAGE: usize = 0x1000;

/// RAM in pages shared between clones until written, so that a snapshot of the machine
/// costs little more than the pages changed since.
#[derive(Clone)]
pub(crate) struct Paged(Vec<Arc<[u8; PAGE]>>);

impl Paged {
    fn new(size: usize) -> Paged {
        // All pages start as the same page of zeros.
        let zeros = Arc::new([0; PAGE]);
        Paged((0..size / PAGE).map(|_| zeros.clone()).collect())
    }

    fn r8(&self, o: usize) -> u8 {
        self.0[o / PAGE][o % PAGE]
    }

    fn r16(&self, o: usize) -> u16 {
        let p = &self.0[o / PAGE];
        let o = o % PAGE;
        u16::from_le_bytes([p[o], p[o + 1]])
    }

    fn r32(&self, o: usize) -> u32 {
        let p = &self.0[o / PAGE];
        let o = o % PAGE;
        u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]])
    }

    fn page_mut(&mut self, o: usize) -> &mut [u8; PAGE] {
        Arc::make_mut(&mut self.0[o / PAGE])
    }

    fn w8(&mut self, o: usize, v: u8) {
        self.page_mut(o)[o % PAGE] = v;
    }

    fn w16(&mut self, o: usize, v: u16) {
        let at = o % PAGE;
        self.page_mut(o)[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn w32(&mut self, o: usize, v: u32) {
        let at = o % PAGE;
        self.page_mut(o)[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn hash(&self, mut h: u64) -> u64 {
        for page in &self.0 {
            let (chunks, _) = page.as_chunks::<8>();
            for c in chunks {
                h = (h ^ u64::from_le_bytes(*c))
                    .wrapping_mul(0x0000_0100_0000_01B3)
                    .rotate_left(23);
            }
        }
        h
    }
}

/// Main memory: 4 MiB at 0x02000000, mirrored up to 0x02FFFFFF.
pub const MAIN_SIZE: usize = 0x40_0000;
/// The work RAM the ARM9 hands over, 32 KiB mirrored from 0x03000000, and the ARM7's own
/// 64 KiB from 0x03800000.
const SHARED_SIZE: usize = 0x8000;
const WRAM_SIZE: usize = 0x1_0000;

#[derive(Clone)]
pub struct Ram {
    main: Paged,
    shared: Paged,
    wram: Paged,
}

/// Which RAM `addr` is in, and where. Accesses are aligned, so none crosses a page.
enum Place {
    Main(usize),
    Shared(usize),
    Wram(usize),
    None,
}

fn place(addr: u32) -> Place {
    match addr >> 24 {
        0x02 => Place::Main(addr as usize & (MAIN_SIZE - 1)),
        0x03 if addr & 0x0080_0000 == 0 => Place::Shared(addr as usize & (SHARED_SIZE - 1)),
        0x03 => Place::Wram(addr as usize & (WRAM_SIZE - 1)),
        _ => Place::None,
    }
}

macro_rules! access {
    ($read:ident, $write:ident, $r:ident, $w:ident, $t:ty) => {
        pub fn $read(&self, addr: u32) -> $t {
            match place(addr) {
                Place::Main(o) => self.main.$r(o),
                Place::Shared(o) => self.shared.$r(o),
                Place::Wram(o) => self.wram.$r(o),
                Place::None => 0,
            }
        }

        pub fn $write(&mut self, addr: u32, v: $t) {
            match place(addr) {
                Place::Main(o) => self.main.$w(o, v),
                Place::Shared(o) => self.shared.$w(o, v),
                Place::Wram(o) => self.wram.$w(o, v),
                Place::None => {}
            }
        }
    };
}

impl Ram {
    pub(crate) fn new() -> Ram {
        Ram {
            main: Paged::new(MAIN_SIZE),
            shared: Paged::new(SHARED_SIZE),
            wram: Paged::new(WRAM_SIZE),
        }
    }

    /// Whether `addr` is RAM.
    pub fn contains(addr: u32) -> bool {
        !matches!(place(addr), Place::None)
    }

    access!(read8, write8, r8, w8, u8);
    access!(read16, write16, r16, w16, u16);
    access!(read32, write32, r32, w32, u32);

    /// Copy `data` to `addr` on.
    pub fn load(&mut self, addr: u32, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            self.write8(addr.wrapping_add(i as u32), b);
        }
    }

    /// A hash of the ARM7's own RAM, where the sound driver keeps its state.
    pub(crate) fn state_hash(&self) -> u64 {
        self.wram.hash(self.shared.hash(0xcbf2_9ce4_8422_2325))
    }
}
