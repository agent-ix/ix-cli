// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lets one program read one item of a disposable Keychain, without a dialog (FR-079).
//!
//! macOS asks the user before a program reads an item that another program created.
//! "Always Allow" adds that program to the item's trusted applications and its code identity
//! to the item's partition list. macOS keeps partition lists in every Keychain under a
//! `Library/Keychains` directory, as the login Keychain is. This tool makes the same two
//! changes, authorized by the Keychain password. It leaves the item, its value and its other
//! access entries alone, and accepts only an `ix-test-*` Keychain.
//!
//! This file is not a Cargo target. The Security calls need `unsafe`, which the workspace
//! forbids, so `keyring-platform-matrix.yml` compiles it with `rustc`.
//!
//! Usage: `keychain_approve <keychain> <password> <service> <account> <program>`

use std::error::Error;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::process::Command;
use std::ptr;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Ref = *const c_void;

/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFArrayCreateMutableCopy(allocator: Ref, capacity: isize, array: Ref) -> Ref;
    fn CFArrayAppendValue(array: Ref, value: Ref);
    fn CFStringCreateWithBytes(
        allocator: Ref,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        has_byte_order_mark: u8,
    ) -> Ref;
    fn CFStringGetLength(string: Ref) -> isize;
    fn CFStringGetCString(string: Ref, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecACLAuthorizationDecrypt: Ref;
    static kSecACLAuthorizationPartitionID: Ref;
    fn SecKeychainOpen(path: *const c_char, keychain: *mut Ref) -> i32;
    fn SecKeychainFindGenericPassword(
        keychain: Ref,
        service_len: u32,
        service: *const u8,
        account_len: u32,
        account: *const u8,
        password_len: *mut u32,
        password: *mut *mut c_void,
        item: *mut Ref,
    ) -> i32;
    fn SecKeychainItemCopyAccess(item: Ref, access: *mut Ref) -> i32;
    fn SecAccessCopyMatchingACLList(access: Ref, authorization: Ref) -> Ref;
    fn SecACLCopyContents(
        acl: Ref,
        applications: *mut Ref,
        description: *mut Ref,
        prompt: *mut u16,
    ) -> i32;
    fn SecACLSetContents(acl: Ref, applications: Ref, description: Ref, prompt: u16) -> i32;
    fn SecTrustedApplicationCreateFromPath(path: *const c_char, application: *mut Ref) -> i32;
    /// `security set-generic-password-partition-list` uses this call. Security.framework
    /// exports it, but only Apple's private `SecKeychainItemPriv.h` declares it.
    fn SecKeychainItemSetAccessWithPassword(
        item: Ref,
        access: Ref,
        password_len: u32,
        password: *const u8,
    ) -> i32;
}

fn check(status: i32, call: &str) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{call} failed: {status}").into())
    }
}

/// The partition identity that macOS gives an ad-hoc signed program.
fn partition_id(program: &str) -> Result<String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-dvvv", program])
        .output()?;
    let signature = String::from_utf8(output.stderr)?;
    if !signature.contains("Signature=adhoc") {
        return Err(format!("{program} is not ad-hoc signed: {signature}").into());
    }
    let hash = signature
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .ok_or("codesign printed no CDHash")?;
    Ok(format!("cdhash:{hash}"))
}

/// Adds an identity to a partition list, which macOS stores as a hex-encoded property list.
fn extend_partitions(encoded: &str, partition: &str) -> Result<String> {
    let bytes = encoded
        .as_bytes()
        .chunks(2)
        .map(|pair| Ok(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?))
        .collect::<Result<Vec<u8>>>()?;
    let list = String::from_utf8(bytes)?;
    let (head, tail) = list
        .rsplit_once("</array>")
        .ok_or("the partition list has no array")?;
    let extended = format!("{head}<string>{partition}</string></array>{tail}");
    Ok(extended.bytes().map(|byte| format!("{byte:02x}")).collect())
}

/// Copies a `CFString`.
///
/// # Safety
/// `string` must be a live `CFString`.
unsafe fn copy_text(string: Ref) -> Result<String> {
    // SAFETY: the caller keeps `string` alive, and the buffer holds the longest UTF-8 form
    // of every UTF-16 unit and the closing NUL.
    unsafe {
        let size = CFStringGetLength(string) * 3 + 1;
        let mut buffer = vec![0_u8; usize::try_from(size)?];
        if CFStringGetCString(string, buffer.as_mut_ptr().cast(), size, UTF8) == 0 {
            return Err("unreadable access description".into());
        }
        Ok(CStr::from_bytes_until_nul(&buffer)?.to_str()?.to_owned())
    }
}

/// One access entry of an item.
struct Entry {
    acl: Ref,
    /// Null when every application is trusted.
    trusted: Ref,
    description: Ref,
    prompt: u16,
}

impl Entry {
    /// Finds the single entry that carries `authorization`.
    ///
    /// # Safety
    /// `access` must be a live `SecAccess` and `authorization` one of its constants.
    unsafe fn find(access: Ref, authorization: Ref) -> Result<Self> {
        // SAFETY: the caller vouches for the arguments. The list is checked before use and
        // is never released, so the entry stays valid until the process exits.
        unsafe {
            let entries = SecAccessCopyMatchingACLList(access, authorization);
            if entries.is_null() || CFArrayGetCount(entries) != 1 {
                return Err("expected exactly one matching access entry".into());
            }
            let mut entry = Self {
                acl: CFArrayGetValueAtIndex(entries, 0),
                trusted: ptr::null(),
                description: ptr::null(),
                prompt: 0,
            };
            check(
                SecACLCopyContents(
                    entry.acl,
                    &raw mut entry.trusted,
                    &raw mut entry.description,
                    &raw mut entry.prompt,
                ),
                "SecACLCopyContents",
            )?;
            Ok(entry)
        }
    }

    /// Replaces the trusted applications and description of the entry.
    ///
    /// # Safety
    /// `trusted` must be null or a live `CFArray`, and `description` a live `CFString`.
    unsafe fn set(&self, trusted: Ref, description: Ref) -> Result<()> {
        // SAFETY: the caller vouches for the arguments and `find` for the entry.
        let status = unsafe { SecACLSetContents(self.acl, trusted, description, self.prompt) };
        check(status, "SecACLSetContents")
    }
}

/// Reads the access settings of an item.
///
/// # Safety
/// `item` must be a live `SecKeychainItem`.
unsafe fn copy_access(item: Ref) -> Result<Ref> {
    let mut access = ptr::null();
    // SAFETY: the caller vouches for `item`.
    let status = unsafe { SecKeychainItemCopyAccess(item, &raw mut access) };
    check(status, "SecKeychainItemCopyAccess")?;
    Ok(access)
}

/// Writes changed access settings back, authorized by the Keychain password.
///
/// # Safety
/// `item` must be a live `SecKeychainItem` and `access` its live settings.
unsafe fn set_access(item: Ref, access: Ref, password: &str) -> Result<()> {
    let len = u32::try_from(password.len())?;
    // SAFETY: the caller vouches for both objects, and `password` outlives the call.
    let status =
        unsafe { SecKeychainItemSetAccessWithPassword(item, access, len, password.as_ptr()) };
    check(status, "SecKeychainItemSetAccessWithPassword")
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [keychain_path, password, service, account, program] = arguments.as_slice() else {
        return Err("usage: <keychain> <password> <service> <account> <program>".into());
    };
    let name = Path::new(keychain_path).file_name().unwrap_or_default();
    if !name.as_encoded_bytes().starts_with(b"ix-test-") {
        return Err("only a disposable ix-test-* Keychain is accepted".into());
    }
    let partition = partition_id(program)?;
    let keychain_path = CString::new(keychain_path.as_str())?;
    let program_path = CString::new(program.as_str())?;

    // SAFETY: every pointer is null where the call allows it, or refers to a live local or
    // to an object that a checked call returned. Nothing is released before the process exits.
    unsafe {
        let mut keychain = ptr::null();
        check(
            SecKeychainOpen(keychain_path.as_ptr(), &raw mut keychain),
            "SecKeychainOpen",
        )?;
        // This lookup does not ask for the value, so it needs no access to it.
        let mut item = ptr::null();
        check(
            SecKeychainFindGenericPassword(
                keychain,
                u32::try_from(service.len())?,
                service.as_ptr(),
                u32::try_from(account.len())?,
                account.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut item,
            ),
            "SecKeychainFindGenericPassword",
        )?;
        let access = copy_access(item)?;
        let read = Entry::find(access, kSecACLAuthorizationDecrypt)?;
        if !read.trusted.is_null() {
            let mut application = ptr::null();
            check(
                SecTrustedApplicationCreateFromPath(program_path.as_ptr(), &raw mut application),
                "SecTrustedApplicationCreateFromPath",
            )?;
            let trusted = CFArrayCreateMutableCopy(ptr::null(), 0, read.trusted);
            CFArrayAppendValue(trusted, application);
            read.set(trusted, read.description)?;
            set_access(item, access, password)
                .map_err(|error| format!("adding the trusted application: {error}"))?;
        }

        let access = copy_access(item)?;
        let partitions = Entry::find(access, kSecACLAuthorizationPartitionID)?;
        let extended = extend_partitions(&copy_text(partitions.description)?, &partition)?;
        let description = CFStringCreateWithBytes(
            ptr::null(),
            extended.as_ptr(),
            isize::try_from(extended.len())?,
            UTF8,
            0,
        );
        partitions.set(partitions.trusted, description)?;
        set_access(item, access, password)
            .map_err(|error| format!("extending the partition list: {error}"))?;
    }
    println!("{account} now admits {program} as {partition}");
    Ok(())
}
