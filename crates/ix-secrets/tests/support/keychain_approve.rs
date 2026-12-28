// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Gives one program access to one item of a disposable Keychain, without a dialog.
//!
//! macOS asks the user before a program reads an item that another program created.
//! "Always Allow" adds the reading program to the item's trusted applications and its
//! code identity to the item's partition list, authorized by the Keychain password.
//! This tool makes the same two additions and leaves the item, its value and every
//! other access entry alone. It accepts only an `ix-test-*` Keychain.
//!
//! It is not a Cargo target. The Security calls need `unsafe`, which the workspace
//! forbids, so `keyring-platform-matrix.yml` compiles this file with `rustc`.
//!
//! Usage: `keychain_approve <keychain> <password> <service> <account> <program>`

use std::error::Error;
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::process::Command;
use std::ptr;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Ref = *const c_void;

const UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFArrayCreateMutableCopy(allocator: Ref, capacity: isize, array: Ref) -> Ref;
    fn CFArrayAppendValue(array: Ref, value: Ref);
    fn CFStringCreateWithBytes(a: Ref, bytes: *const u8, len: isize, enc: u32, bom: u8) -> Ref;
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
    fn SecACLCopyContents(acl: Ref, apps: *mut Ref, description: *mut Ref, prompt: *mut u16)
    -> i32;
    fn SecACLSetContents(acl: Ref, apps: Ref, description: Ref, prompt: u16) -> i32;
    fn SecTrustedApplicationCreateFromPath(path: *const c_char, app: *mut Ref) -> i32;
    /// Exported by Security.framework and used by `security set-generic-password-partition-list`,
    /// but declared only in Apple's private `SecKeychainItemPriv.h`.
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

/// The partition identity that macOS gives a program without an Apple-issued signature.
fn partition_id(program: &str) -> Result<String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-dvvv", program])
        .output()?;
    let text = String::from_utf8(output.stderr)?;
    if !text.contains("Signature=adhoc") {
        return Err(format!("{program} is not ad-hoc signed:\n{text}").into());
    }
    let hash = text
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .ok_or("codesign printed no CDHash")?;
    Ok(format!("cdhash:{hash}"))
}

/// Adds one entry to the hex-encoded property list that holds an item's partitions.
fn extend_partitions(description: &str, partition: &str) -> Result<String> {
    let bytes = (0..description.len())
        .step_by(2)
        .map(|at| {
            let pair = description.get(at..at + 2).ok_or("odd partition payload")?;
            Ok(u8::from_str_radix(pair, 16)?)
        })
        .collect::<Result<Vec<u8>>>()?;
    let plist = String::from_utf8(bytes)?;
    let (head, tail) = plist
        .rsplit_once("</array>")
        .ok_or("the partition payload has no array")?;
    println!("partitions before: {}", head.replace(['\n', '\t'], " "));
    let extended = format!("{head}<string>{partition}</string></array>{tail}");
    Ok(extended.bytes().map(|byte| format!("{byte:02x}")).collect())
}

fn text(string: Ref) -> Result<String> {
    // SAFETY: `string` is a live CFString; the buffer holds four bytes for each unit and a NUL.
    unsafe {
        let size = CFStringGetLength(string) * 4 + 1;
        let mut buffer = vec![0_u8; usize::try_from(size)?];
        if CFStringGetCString(string, buffer.as_mut_ptr().cast(), size, UTF8) == 0 {
            return Err("unreadable access description".into());
        }
        buffer.truncate(buffer.iter().position(|byte| *byte == 0).unwrap_or(0));
        Ok(String::from_utf8(buffer)?)
    }
}

/// The only access entry of the item that carries `authorization`.
fn single_entry(access: Ref, authorization: Ref) -> Result<Ref> {
    // SAFETY: both arguments are live; the returned array is checked before use and never
    // released, so its entry stays valid until this short process exits.
    unsafe {
        let entries = SecAccessCopyMatchingACLList(access, authorization);
        if entries.is_null() || CFArrayGetCount(entries) != 1 {
            return Err("expected exactly one matching access entry".into());
        }
        Ok(CFArrayGetValueAtIndex(entries, 0))
    }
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
    let keychain_c = CString::new(keychain_path.as_str())?;
    let program_c = CString::new(program.as_str())?;

    // SAFETY: every pointer refers to a live local or to an object returned by a call that
    // succeeded. Objects are not released: the process exits right after the last call.
    unsafe {
        let mut keychain = ptr::null();
        check(SecKeychainOpen(keychain_c.as_ptr(), &raw mut keychain), "SecKeychainOpen")?;
        let mut item = ptr::null();
        // No value is requested, so this lookup needs no access to the secret.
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
        let mut access = ptr::null();
        check(SecKeychainItemCopyAccess(item, &raw mut access), "SecKeychainItemCopyAccess")?;

        let decrypt = single_entry(access, kSecACLAuthorizationDecrypt)?;
        let (mut apps, mut description, mut prompt) = (ptr::null(), ptr::null(), 0);
        check(
            SecACLCopyContents(decrypt, &raw mut apps, &raw mut description, &raw mut prompt),
            "SecACLCopyContents(decrypt)",
        )?;
        // A null list means that every application is already trusted.
        if !apps.is_null() {
            let mut app = ptr::null();
            check(
                SecTrustedApplicationCreateFromPath(program_c.as_ptr(), &raw mut app),
                "SecTrustedApplicationCreateFromPath",
            )?;
            let extended = CFArrayCreateMutableCopy(ptr::null(), 0, apps);
            CFArrayAppendValue(extended, app);
            check(
                SecACLSetContents(decrypt, extended, description, prompt),
                "SecACLSetContents(decrypt)",
            )?;
        }

        let partitions = single_entry(access, kSecACLAuthorizationPartitionID)?;
        let (mut apps, mut description, mut prompt) = (ptr::null(), ptr::null(), 0);
        check(
            SecACLCopyContents(partitions, &raw mut apps, &raw mut description, &raw mut prompt),
            "SecACLCopyContents(partition)",
        )?;
        let payload = extend_partitions(&text(description)?, &partition)?;
        let payload = CFStringCreateWithBytes(
            ptr::null(),
            payload.as_ptr(),
            isize::try_from(payload.len())?,
            UTF8,
            0,
        );
        check(
            SecACLSetContents(partitions, apps, payload, prompt),
            "SecACLSetContents(partition)",
        )?;
        check(
            SecKeychainItemSetAccessWithPassword(
                item,
                access,
                u32::try_from(password.len())?,
                password.as_ptr(),
            ),
            "SecKeychainItemSetAccessWithPassword",
        )?;
    }
    println!("approved {program} as {partition} for {account}");
    Ok(())
}
