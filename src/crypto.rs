//! AES-128 (FIPS-197) with the modes Switch content uses: ECB, CTR and Nintendo-style XTS.

pub(crate) const SBOX: [u8; 256] = {
    let mut s = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        // p *= 3
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
        // q /= 3
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 { q ^= 0x09; }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        s[p as usize] = x ^ 0x63;
        if p == 1 { break; }
    }
    s[0] = 0x63;
    s
};

pub(crate) const INV_SBOX: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 { inv[SBOX[i] as usize] = i as u8; i += 1; }
    inv
};

pub(crate) fn xtime(b: u8) -> u8 { (b << 1) ^ if b & 0x80 != 0 { 0x1B } else { 0 } }
pub(crate) fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 { if b & 1 != 0 { r ^= a; } a = xtime(a); b >>= 1; }
    r
}

#[derive(Clone)]
pub struct Aes128 {
    rk: [[u8; 16]; 11],
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [[0u8; 16]; 11];
        rk[0] = *key;
        let mut rcon = 1u8;
        for r in 1..11 {
            let prev = rk[r - 1];
            let mut t = [prev[13], prev[14], prev[15], prev[12]];
            for b in &mut t { *b = SBOX[*b as usize]; }
            t[0] ^= rcon;
            rcon = xtime(rcon);
            let mut k = [0u8; 16];
            for i in 0..4 { k[i] = prev[i] ^ t[i]; }
            for i in 4..16 { k[i] = prev[i] ^ k[i - 4]; }
            rk[r] = k;
        }
        Aes128 { rk }
    }

    pub fn encrypt(&self, b: &mut [u8; 16]) {
        let x = |b: &mut [u8; 16], k: &[u8; 16]| for i in 0..16 { b[i] ^= k[i]; };
        x(b, &self.rk[0]);
        for r in 1..11 {
            for v in b.iter_mut() { *v = SBOX[*v as usize]; }
            // shift rows
            let t = *b;
            for c in 0..4 { for row in 0..4 { b[c * 4 + row] = t[((c + row) % 4) * 4 + row]; } }
            if r != 10 {
                for c in 0..4 {
                    let a = [b[c * 4], b[c * 4 + 1], b[c * 4 + 2], b[c * 4 + 3]];
                    b[c * 4] = xtime(a[0]) ^ (xtime(a[1]) ^ a[1]) ^ a[2] ^ a[3];
                    b[c * 4 + 1] = a[0] ^ xtime(a[1]) ^ (xtime(a[2]) ^ a[2]) ^ a[3];
                    b[c * 4 + 2] = a[0] ^ a[1] ^ xtime(a[2]) ^ (xtime(a[3]) ^ a[3]);
                    b[c * 4 + 3] = (xtime(a[0]) ^ a[0]) ^ a[1] ^ a[2] ^ xtime(a[3]);
                }
            }
            x(b, &self.rk[r]);
        }
    }

    pub fn decrypt(&self, b: &mut [u8; 16]) {
        let x = |b: &mut [u8; 16], k: &[u8; 16]| for i in 0..16 { b[i] ^= k[i]; };
        x(b, &self.rk[10]);
        for r in (0..10).rev() {
            let t = *b;
            for c in 0..4 { for row in 0..4 { b[((c + row) % 4) * 4 + row] = t[c * 4 + row]; } }
            for v in b.iter_mut() { *v = INV_SBOX[*v as usize]; }
            x(b, &self.rk[r]);
            if r != 0 {
                for c in 0..4 {
                    let a = [b[c * 4], b[c * 4 + 1], b[c * 4 + 2], b[c * 4 + 3]];
                    b[c * 4] = mul(a[0], 14) ^ mul(a[1], 11) ^ mul(a[2], 13) ^ mul(a[3], 9);
                    b[c * 4 + 1] = mul(a[0], 9) ^ mul(a[1], 14) ^ mul(a[2], 11) ^ mul(a[3], 13);
                    b[c * 4 + 2] = mul(a[0], 13) ^ mul(a[1], 9) ^ mul(a[2], 14) ^ mul(a[3], 11);
                    b[c * 4 + 3] = mul(a[0], 11) ^ mul(a[1], 13) ^ mul(a[2], 9) ^ mul(a[3], 14);
                }
            }
        }
    }

    pub fn ecb_decrypt(&self, data: &mut [u8]) {
        for c in data.chunks_exact_mut(16) { self.decrypt(c.try_into().unwrap()); }
    }

    /// CTR mode; `ctr` is the 16-byte big-endian counter block for the start of `data`.
    pub fn ctr(&self, ctr: [u8; 16], data: &mut [u8]) {
        let mut c = u128::from_be_bytes(ctr);
        for chunk in data.chunks_mut(16) {
            let mut ks = c.to_be_bytes();
            self.encrypt(&mut ks);
            for (d, k) in chunk.iter_mut().zip(ks) { *d ^= k; }
            c = c.wrapping_add(1);
        }
    }
}

/// XTS-AES-128 decryption with Nintendo's tweak (sector number stored big-endian).
pub fn xts_decrypt_nintendo(k1: &[u8; 16], k2: &[u8; 16], data: &mut [u8], sector_size: usize, first_sector: u128) {
    let (a1, a2) = (Aes128::new(k1), Aes128::new(k2));
    for (s, sector) in data.chunks_mut(sector_size).enumerate() {
        let mut tweak = (first_sector + s as u128).to_be_bytes();
        a2.encrypt(&mut tweak);
        for block in sector.chunks_exact_mut(16) {
            for i in 0..16 { block[i] ^= tweak[i]; }
            a1.decrypt(block.try_into().unwrap());
            for i in 0..16 { block[i] ^= tweak[i]; }
            // tweak *= x in GF(2^128), little-endian byte order
            let mut carry = 0u8;
            for b in tweak.iter_mut() {
                let nc = *b >> 7;
                *b = (*b << 1) | carry;
                carry = nc;
            }
            if carry != 0 { tweak[0] ^= 0x87; }
        }
    }
}

pub fn hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 { return None; }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fips197_vector() {
        let key: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").unwrap().try_into().unwrap();
        let mut b: [u8; 16] = hex("00112233445566778899aabbccddeeff").unwrap().try_into().unwrap();
        let a = Aes128::new(&key);
        a.encrypt(&mut b);
        assert_eq!(b.to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a").unwrap());
        a.decrypt(&mut b);
        assert_eq!(b.to_vec(), hex("00112233445566778899aabbccddeeff").unwrap());
    }
    #[test]
    fn sp800_38a_ctr_vector() {
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").unwrap().try_into().unwrap();
        let ctr: [u8; 16] = hex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").unwrap().try_into().unwrap();
        let mut d = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51").unwrap();
        Aes128::new(&key).ctr(ctr, &mut d);
        assert_eq!(d, hex("874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff").unwrap());
    }
    #[test]
    fn ieee1619_xts_vector() {
        // IEEE 1619 vector 2: key1 = 11.., key2 = 22.., data unit 0x3333333333 (little-endian tweak),
        // checked through our big-endian (Nintendo) variant by passing the byte-swapped sector number.
        let k1 = [0x11u8; 16];
        let k2 = [0x22u8; 16];
        let mut ct = hex("c454185e6a16936e39334038acef838bfb186fff7480adc4289382ecd6d394f0").unwrap();
        let sector_le = 0x3333333333u128;
        let be_equiv = u128::from_le_bytes(sector_le.to_le_bytes()).swap_bytes();
        xts_decrypt_nintendo(&k1, &k2, &mut ct, 32, be_equiv);
        assert_eq!(ct, vec![0x44u8; 32]);
    }
}

/// ARMv8 AESE/AESD core: AddRoundKey (xor) was done by the caller; (Inv)ShiftRows + (Inv)SubBytes.
pub fn aes_round_bytes(b: [u8; 16], decrypt: bool) -> [u8; 16] {
    let mut o = [0u8; 16];
    for c in 0..4 {
        for r in 0..4 {
            if decrypt {
                o[((c + r) % 4) * 4 + r] = INV_SBOX[b[c * 4 + r] as usize];
            } else {
                o[c * 4 + r] = SBOX[b[((c + r) % 4) * 4 + r] as usize];
            }
        }
    }
    o
}

pub fn aes_mix_columns(b: [u8; 16], inverse: bool) -> [u8; 16] {
    let mut o = [0u8; 16];
    for c in 0..4 {
        let a = [b[c * 4], b[c * 4 + 1], b[c * 4 + 2], b[c * 4 + 3]];
        let m: [u8; 4] = if inverse { [14, 11, 13, 9] } else { [2, 3, 1, 1] };
        for r in 0..4 {
            o[c * 4 + r] = mul(a[r], m[0]) ^ mul(a[(r + 1) % 4], m[1]) ^ mul(a[(r + 2) % 4], m[2]) ^ mul(a[(r + 3) % 4], m[3]);
        }
    }
    o
}
