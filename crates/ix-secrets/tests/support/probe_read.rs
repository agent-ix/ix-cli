// Temporary diagnostic: read one item with dialogs disabled and print the OSStatus.
use std::ffi::c_void;
use std::ptr;
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainSetUserInteractionAllowed(state: u8) -> i32;
    fn SecKeychainFindGenericPassword(k: *const c_void, sl: u32, s: *const u8, al: u32, a: *const u8, pl: *mut u32, p: *mut *mut c_void, i: *mut *const c_void) -> i32;
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (mut n, mut p) = (0u32, ptr::null_mut());
    unsafe {
        let s = SecKeychainSetUserInteractionAllowed(0);
        let r = SecKeychainFindGenericPassword(ptr::null(), a[1].len() as u32, a[1].as_ptr(), a[2].len() as u32, a[2].as_ptr(), &mut n, &mut p, ptr::null_mut());
        let v = if r == 0 { String::from_utf8_lossy(std::slice::from_raw_parts(p.cast::<u8>(), n as usize)).into_owned() } else { String::new() };
        println!("interaction-off={s} read {} -> OSStatus {r} {v}", a[2]);
    }
}
