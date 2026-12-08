// In-process test of save files (src/save.rs): reads a save through the hooked
// functions like the game does, and writes a copy of what it saw.
//   savetest <save> <out>
use std::ffi::c_void;
type P = *mut c_void;
#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: P, disp: u32, flags: u32, t: P) -> P;
    fn ReadFile(h: P, buf: *mut u8, n: u32, read: *mut u32, ovl: P) -> i32;
    fn WriteFile(h: P, buf: *const u8, n: u32, wr: *mut u32, ovl: P) -> i32;
    fn SetFilePointerEx(h: P, dist: i64, newpos: *mut i64, method: u32) -> i32;
    fn GetFileSizeEx(h: P, out: *mut i64) -> i32;
    fn CloseHandle(h: P) -> i32;
    fn Sleep(ms: u32);
    fn LoadLibraryA(n: *const u8) -> P;
}
unsafe fn open(p: &str, access: u32, disp: u32) -> P {
    let w: Vec<u16> = p.encode_utf16().chain(Some(0)).collect();
    let h = CreateFileW(w.as_ptr(), access, 1, std::ptr::null_mut(), disp, 0x80, std::ptr::null_mut());
    assert!(h as isize != -1, "cannot open {p}");
    h
}
unsafe fn rd(h: P, n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    let mut got = 0u32;
    assert!(ReadFile(h, v.as_mut_ptr(), n as u32, &mut got, std::ptr::null_mut()) != 0);
    v.truncate(got as usize);
    v
}
fn main() {
    unsafe {
        println!("dll {:p}", LoadLibraryA(b"d3d11.dll\0".as_ptr()));
        Sleep(500);
        let a: Vec<String> = std::env::args().collect();
        // the HQ setting must be seen first, as in the game
        let g = open("GraphicsRules.sgr", 0x8000_0000, 3);
        rd(g, 1000);
        CloseHandle(g);
        // whole, in odd pieces
        let h = open(&a[1], 0x8000_0000, 3);
        let mut sz = 0i64;
        GetFileSizeEx(h, &mut sz);
        let mut all = Vec::new();
        loop {
            let d = rd(h, 77_777);
            if d.is_empty() {
                break;
            }
            all.extend_from_slice(&d);
        }
        assert_eq!(all.len() as i64, sz);
        // random access, relative to the end too
        let mut s = 12345u64;
        for _ in 0..500 {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let pos = (s >> 20) as usize % all.len();
            let n = 1 + (s >> 45) as usize % 50_000;
            if s & 0x10000 != 0 {
                SetFilePointerEx(h, pos as i64, std::ptr::null_mut(), 0);
            } else {
                SetFilePointerEx(h, pos as i64 - sz, std::ptr::null_mut(), 2);
            }
            let d = rd(h, n);
            assert!(d[..] == all[pos..(pos + n).min(all.len())], "read at {pos}");
        }
        CloseHandle(h);
        println!("real {} seen {}", std::fs::metadata(&a[1]).unwrap().len(), sz);
        std::fs::write(format!("{}.seen", a[2]), &all).unwrap_or_default();
        // written the way the game would
        let w = open(&a[2], 0x4000_0000, 2);
        let mut n = 0u32;
        assert!(WriteFile(w, all.as_ptr(), all.len() as u32, &mut n, std::ptr::null_mut()) != 0);
        assert_eq!(n as usize, all.len());
        CloseHandle(w);
        // opened for writing too: must be the plain file
        let h = open(&a[2], 0xC000_0000, 3);
        GetFileSizeEx(h, &mut sz);
        assert_eq!(sz as usize, all.len());
        CloseHandle(h);
    }
}
