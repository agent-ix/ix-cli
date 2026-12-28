// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Agent-IX

//! Lets one program read one item of a disposable Keychain, without a dialog (FR-079).
//!
//! macOS asks the user before a program reads an item that another program created.
//! "Always Allow" adds the reading program to the item's trusted applications. This tool
//! makes that change, authorized by the Keychain password. It leaves the item, its value
//! and its other access entries alone, and accepts only an `ix-test-*` Keychain.
//!
//! With System Integrity Protection on, macOS also checks an item's partition list. This
//! tool refuses such an item, because a trusted application alone would not be enough.
//!
//! This file is not a Cargo target. The Security calls need `unsafe`, which the workspace
//! forbids, so `keyring-platform-matrix.yml` compiles it with `rustc`.
//!
//! Usage: `keychain_approve <keychain> <password> <service> <account> <program>`

use std::error::Error;
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::ptr;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Ref = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFArrayCreateMutableCopy(allocator: Ref, capacity: isize, array: Ref) -> Ref;
    fn CFArrayAppendValue(array: Ref, value: Ref);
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

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [keychain_path, password, service, account, program] = arguments.as_slice() else {
        return Err("usage: <keychain> <password> <service> <account> <program>".into());
    };
    let name = Path::new(keychain_path).file_name().unwrap_or_default();
    if !name.as_encoded_bytes().starts_with(b"ix-test-") {
        return Err("only a disposable ix-test-* Keychain is accepted".into());
    }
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
        let mut access = ptr::null();
        check(
            SecKeychainItemCopyAccess(item, &raw mut access),
            "SecKeychainItemCopyAccess",
        )?;

        let partitions = SecAccessCopyMatchingACLList(access, kSecACLAuthorizationPartitionID);
        if !partitions.is_null() && CFArrayGetCount(partitions) != 0 {
            return Err("this host checks partition lists; a person must approve access".into());
        }
        let entries = SecAccessCopyMatchingACLList(access, kSecACLAuthorizationDecrypt);
        if entries.is_null() || CFArrayGetCount(entries) != 1 {
            return Err("expected exactly one access entry for reading".into());
        }
        let entry = CFArrayGetValueAtIndex(entries, 0);
        let (mut trusted, mut description, mut prompt) = (ptr::null(), ptr::null(), 0);
        check(
            SecACLCopyContents(
                entry,
                &raw mut trusted,
                &raw mut description,
                &raw mut prompt,
            ),
            "SecACLCopyContents",
        )?;
        if trusted.is_null() {
            return Err("the item already trusts every application".into());
        }
        let mut application = ptr::null();
        check(
            SecTrustedApplicationCreateFromPath(program_path.as_ptr(), &raw mut application),
            "SecTrustedApplicationCreateFromPath",
        )?;
        let extended = CFArrayCreateMutableCopy(ptr::null(), 0, trusted);
        CFArrayAppendValue(extended, application);
        check(
            SecACLSetContents(entry, extended, description, prompt),
            "SecACLSetContents",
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
    println!("{account} now trusts {program}");
    Ok(())
}
