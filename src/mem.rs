// Guest memory: a list of mapped regions (flat byte buffers).
pub struct Region {
    pub base: u64,
    pub data: Vec<u8>,
}

pub struct Memory {
    pub regions: Vec<Region>,
    last: usize,
}

#[derive(Debug)]
pub struct Fault(pub u64);

impl Memory {
    pub fn new() -> Self {
        Memory { regions: Vec::new(), last: 0 }
    }

    pub fn map(&mut self, base: u64, size: usize) {
        self.regions.push(Region { base, data: vec![0; size] });
    }

    // Remove the region starting exactly at `base`; returns its bytes.
    pub fn unmap(&mut self, base: u64) -> Option<Vec<u8>> {
        let idx = self.regions.iter().position(|r| r.base == base)?;
        self.last = 0;
        Some(self.regions.remove(idx).data)
    }

    pub fn is_mapped(&self, addr: u64) -> bool {
        self.regions.iter().any(|r| addr >= r.base && addr < r.base + r.data.len() as u64)
    }

    fn find(&mut self, addr: u64, len: usize) -> Result<(&mut Vec<u8>, usize), Fault> {
        // Fast path: most accesses hit the same region as the previous one.
        if let Some(r) = self.regions.get(self.last) {
            if addr >= r.base && addr + len as u64 <= r.base + r.data.len() as u64 {
                let off = (addr - r.base) as usize;
                return Ok((&mut self.regions[self.last].data, off));
            }
        }
        for (i, r) in self.regions.iter().enumerate() {
            if addr >= r.base && addr + len as u64 <= r.base + r.data.len() as u64 {
                self.last = i;
                let off = (addr - r.base) as usize;
                return Ok((&mut self.regions[i].data, off));
            }
        }
        Err(Fault(addr))
    }

    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), Fault> {
        let (d, o) = self.find(addr, buf.len())?;
        buf.copy_from_slice(&d[o..o + buf.len()]);
        Ok(())
    }

    pub fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), Fault> {
        let (d, o) = self.find(addr, buf.len())?;
        d[o..o + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    #[inline]
    pub fn read_n(&mut self, addr: u64, size: usize) -> Result<u64, Fault> {
        let (d, o) = self.find(addr, size)?;
        Ok(match size {
            1 => d[o] as u64,
            2 => u16::from_le_bytes([d[o], d[o + 1]]) as u64,
            4 => u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as u64,
            8 => u64::from_le_bytes(d[o..o + 8].try_into().unwrap()),
            _ => {
                let mut b = [0u8; 8];
                b[..size].copy_from_slice(&d[o..o + size]);
                u64::from_le_bytes(b)
            }
        })
    }

    pub fn write_n(&mut self, addr: u64, size: usize, v: u64) -> Result<(), Fault> {
        self.write(addr, &v.to_le_bytes()[..size])
    }
}
