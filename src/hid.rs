// Writes controller state into the hid shared memory block that libnx reads.
// Offsets taken from libnx 4.12 headers (computed with offsetof via the devkitA64 compiler).
use crate::mem::Memory;

const NPAD: u64 = 0x9A00;
const NPAD_ENTRY: u64 = 0x5000;
const FULL_KEY_LIFO: u64 = 0x28;
const HANDHELD_LIFO: u64 = 0x378;
const DEVICE_TYPE: u64 = 0x4188;
const LIFO_STORAGE: u64 = 0x20;
const STORAGE_STRIDE: u64 = 0x30;
const LIFO_ENTRIES: u64 = 17;

pub mod btn {
    pub const A: u64 = 1 << 0;
    pub const B: u64 = 1 << 1;
    pub const X: u64 = 1 << 2;
    pub const Y: u64 = 1 << 3;
    pub const L: u64 = 1 << 6;
    pub const R: u64 = 1 << 7;
    pub const ZL: u64 = 1 << 8;
    pub const ZR: u64 = 1 << 9;
    pub const PLUS: u64 = 1 << 10;
    pub const MINUS: u64 = 1 << 11;
    pub const LEFT: u64 = 1 << 12;
    pub const UP: u64 = 1 << 13;
    pub const RIGHT: u64 = 1 << 14;
    pub const DOWN: u64 = 1 << 15;
}

pub fn write_npad(mem: &mut Memory, shmem: u64, sampling: u64, buttons: u64) {
    // Fill npad No1 (index 0) and Handheld (index 8).
    for idx in [0u64, 8] {
        let e = shmem + NPAD + idx * NPAD_ENTRY;
        let _ = mem.write_n(e, 4, 0x3); // style_set: FullKey | Handheld
        let _ = mem.write_n(e + DEVICE_TYPE, 4, 0xF);
        for lifo in [FULL_KEY_LIFO, HANDHELD_LIFO] {
            let l = e + lifo;
            let _ = mem.write_n(l + 8, 8, LIFO_ENTRIES); // buffer_count
            let _ = mem.write_n(l + 16, 8, 0); // tail
            let _ = mem.write_n(l + 24, 8, 1); // count
            for k in 0..LIFO_ENTRIES {
                let s = l + LIFO_STORAGE + k * STORAGE_STRIDE;
                let _ = mem.write_n(s, 8, sampling);
                let _ = mem.write_n(s + 8, 8, sampling); // state.sampling_number
                let _ = mem.write_n(s + 16, 8, buttons);
                let _ = mem.write_n(s + 0x28, 4, 1); // attributes: IsConnected
            }
        }
    }
}
