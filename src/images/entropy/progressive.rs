//! Spectral selection without successive approximation. DC stays interleaved.
//! Each AC scan holds one component, with luma split after zigzag position 5.
//! No coefficient storage: only pending zero runs cross block boundaries.

use super::{Codes, Frequencies, Writer, write_table};

struct Table {
    freq: Frequencies,
    codes: Option<Codes>,
}

impl Table {
    fn new() -> Self {
        Self {
            freq: [0; 256],
            codes: None,
        }
    }

    fn send(&mut self, bits: &mut Writer, symbol: u8, extra: u8, value: u32) {
        if let Some(codes) = &self.codes {
            let (code, len) = codes[symbol as usize];
            bits.put((u32::from(code) << extra) | value, len + extra);
        } else {
            self.freq[symbol as usize] += 1;
        }
    }

    fn prepare(&mut self, out: &mut Vec<u8>, id: u8) -> Option<()> {
        let start = out.len();
        out.extend_from_slice(&[0xff, 0xc4, 0, 0, id]);
        self.codes = Some(write_table(&self.freq, out)?);
        let len = (out.len() - start - 2) as u16;
        out[start + 2..start + 4].copy_from_slice(&len.to_be_bytes());
        Some(())
    }
}

struct Band {
    table: Table,
    bits: Writer,
    component: u8,
    start: u8,
    end: u8,
    next: u8,
    eob: u32,
}

impl Band {
    fn new(component: u8, start: u8, end: u8) -> Self {
        Self {
            table: Table::new(),
            bits: Writer::default(),
            component,
            start,
            end,
            next: start,
            eob: 0,
        }
    }

    fn flush(&mut self) {
        if self.eob != 0 {
            // The high nibble encodes the number of additional bits. The
            // leading one is implicit and 0xf0 is reserved for 16 zeroes.
            let r = self.eob.ilog2() as u8;
            self.table
                .send(&mut self.bits, r << 4, r, self.eob - (1 << r));
            self.eob = 0;
        }
    }

    fn nonzero(&mut self, pos: u8, size: u8, value: u32) {
        self.flush();
        let mut run = pos - self.next;
        while run >= 16 {
            self.table.send(&mut self.bits, 0xf0, 0, 0);
            run -= 16;
        }
        self.table
            .send(&mut self.bits, (run << 4) | size, size, value);
        self.next = pos + 1;
    }

    fn end_block(&mut self) {
        if self.next <= self.end {
            self.eob += 1;
            if self.eob == 32767 {
                self.flush();
            }
        }
        self.next = self.start;
    }
}

pub(super) struct Scans {
    dc: Writer,
    luma: Table,
    chroma: Option<Table>,
    ac: Vec<Band>,
}

impl Scans {
    pub(super) fn new(color: bool) -> Self {
        let mut ac = vec![Band::new(1, 1, 5), Band::new(1, 6, 63)];
        if color {
            ac.extend([Band::new(2, 1, 63), Band::new(3, 1, 63)]);
        }
        Self {
            dc: Writer::default(),
            luma: Table::new(),
            chroma: color.then(Table::new),
            ac,
        }
    }

    pub(super) fn add(&mut self, component: usize, first: u8, symbol: u8, value: u32) {
        if first == 0 {
            let table = if component == 0 {
                &mut self.luma
            } else {
                self.chroma.as_mut().unwrap()
            };
            table.send(&mut self.dc, symbol, symbol, value);
            return;
        }
        let pos = first + (symbol >> 4);
        let size = symbol & 15;
        if size != 0 {
            let band = if component == 0 {
                usize::from(pos > 5)
            } else {
                component + 1
            };
            self.ac[band].nonzero(pos, size, value);
        }
        if symbol == 0 || pos == 63 {
            if component == 0 {
                self.ac[0].end_block();
                self.ac[1].end_block();
            } else {
                self.ac[component + 1].end_block();
            }
        }
    }

    pub(super) fn prepare(mut self) -> Option<Self> {
        let out = &mut self.dc.out;
        self.luma.prepare(out, 0)?;
        if let Some(table) = &mut self.chroma {
            table.prepare(out, 1)?;
            out.extend_from_slice(&[0xff, 0xda, 0, 12, 3, 1, 0, 2, 0x10, 3, 0x10, 0, 0, 0]);
        } else {
            out.extend_from_slice(&[0xff, 0xda, 0, 8, 1, 1, 0, 0, 0, 0]);
        }
        for band in &mut self.ac {
            band.flush();
            let out = &mut band.bits.out;
            band.table.prepare(out, 0x10)?;
            out.extend_from_slice(&[
                0xff,
                0xda,
                0,
                8,
                1,
                band.component,
                0,
                band.start,
                band.end,
                0,
            ]);
        }
        Some(self)
    }

    pub(super) fn finish(
        mut self,
        prefix: &[u8],
        frame_marker: usize,
        limit: usize,
    ) -> Option<Vec<u8>> {
        self.dc.put(0x7f, 7);
        let mut length = prefix.len() + self.dc.out.len() + 2;
        for band in &mut self.ac {
            band.flush();
            band.bits.put(0x7f, 7);
            length += band.bits.out.len();
        }
        if length >= limit {
            return None;
        }
        let mut out = Vec::with_capacity(length);
        out.extend_from_slice(prefix);
        out[frame_marker] = 0xc2; // SOF2
        out.extend_from_slice(&self.dc.out);
        for band in self.ac {
            out.extend_from_slice(&band.bits.out);
        }
        out.extend_from_slice(&[0xff, 0xd9]);
        Some(out)
    }
}
