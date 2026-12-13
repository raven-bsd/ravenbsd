// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getipnodebyname(3)` and `freehostent(3)`.
// RavenBSD: transpiled from freebsd:lib/libc/net/name6.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//!
//! Transpiled from FreeBSD `lib/libc/net/name6.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`): validate the address
//! family, answer a literal address directly, look up the name with
//! `gethostbyname2`, copy the static record into one heap block
//! (`_hpcopy`/`_hpaddr`), and for `AF_INET6` add the `::ffff:`-mapped IPv4
//! addresses when `AI_V4MAPPED`/`AI_ALL` ask for them (`_hpmapv6`/`_hpmerge`).
//! `freehostent` frees that block. The donor's RFC-3484 `_hpsort`/`_hpreorder`
//! pass is not applied: Raven's resolver has no sortlist and returns the lookup
//! order; this is the one recorded divergence.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use raven_libc_abi::socket::{AF_INET, AF_INET6};

use super::records::Hostent;

const AI_V4MAPPED: c_int = 0x08;
const AI_ALL: c_int = 0x10;
const AI_ADDRCONFIG: c_int = 0x20;
const HOST_NOT_FOUND: c_int = 1;
const NO_RECOVERY: c_int = 3;
const MAXALIASES: usize = 35;
const MAXADDRS: usize = 35;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(pointer: *mut c_void);
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn inet_pton(af: c_int, text: *const c_char, dst: *mut c_void) -> c_int;
    fn inet_aton(text: *const c_char, address: *mut [u8; 4]) -> c_int;
    fn gethostbyname2(name: *const c_char, af: c_int) -> *mut Hostent;
}

fn align8(value: usize) -> usize {
    (value + 7) & !7
}

unsafe fn cstr_len(text: *const c_char) -> usize {
    let mut length = 0;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    length
}

fn set_error(errp: *mut c_int, value: c_int) {
    if !errp.is_null() {
        // SAFETY: the caller granted a writable int.
        unsafe { *errp = value };
    }
}

fn map_v4(address: &[u8; 4]) -> [u8; 16] {
    let mut mapped = [0u8; 16];
    mapped[10] = 0xff;
    mapped[11] = 0xff;
    mapped[12..].copy_from_slice(address);
    mapped
}

/// `getipnodebyname`.
///
/// # Safety
/// `name` is a NUL-terminated string; `errp` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getipnodebyname(
    name: *const c_char,
    af: c_int,
    flags: c_int,
    errp: *mut c_int,
) -> *mut Hostent {
    if name.is_null() {
        set_error(errp, NO_RECOVERY);
        return ptr::null_mut();
    }
    if af != AF_INET && af != AF_INET6 {
        set_error(errp, NO_RECOVERY);
        return ptr::null_mut();
    }
    if flags & AI_ADDRCONFIG != 0 {
        // SAFETY: a probe socket to test whether the family is configured.
        let fd = unsafe { socket(af, 2, 0) };
        if fd < 0 {
            set_error(errp, HOST_NOT_FOUND);
            return ptr::null_mut();
        }
        // SAFETY: close the probe descriptor.
        unsafe { close(fd) };
    }

    // Literal IPv6 address.
    if af == AF_INET6 {
        let mut address = [0u8; 16];
        // SAFETY: a writable 16-byte address and a NUL-terminated name.
        if unsafe { inet_pton(AF_INET6, name, address.as_mut_ptr().cast()) } == 1 {
            return unsafe { one_address(AF_INET6, name, &address, errp) };
        }
    }
    // Literal IPv4 address (direct or v4-mapped).
    let mut v4 = [0u8; 4];
    // SAFETY: a writable 4-byte address and a NUL-terminated name.
    if unsafe { inet_aton(name, &mut v4) } == 1 {
        if af == AF_INET {
            return unsafe { one_address(AF_INET, name, &v4, errp) };
        }
        if flags & AI_V4MAPPED == 0 {
            set_error(errp, HOST_NOT_FOUND);
            return ptr::null_mut();
        }
        let mapped = map_v4(&v4);
        // SAFETY: name is NUL terminated; mapped is a live 16-byte IPv6 address.
        return unsafe { one_address(AF_INET6, name, &mapped, errp) };
    }

    // SAFETY: the caller's name contract.
    let record = unsafe { gethostbyname2(name, af) };
    if record.is_null() {
        if af == AF_INET6 && flags & AI_V4MAPPED != 0 {
            // SAFETY: the IPv4 lookup uses the same name contract.
            let v4_record = unsafe { gethostbyname2(name, AF_INET) };
            if !v4_record.is_null() {
                return unsafe { map_record(v4_record) };
            }
        }
        // SAFETY: the resolver's own h_errno cell.
        let error = unsafe { crate::netdb::h_errno::h_errno };
        set_error(errp, if error > 0 { error } else { HOST_NOT_FOUND });
        return ptr::null_mut();
    }

    if af == AF_INET6 && flags & AI_ALL != 0 && flags & AI_V4MAPPED != 0 {
        // SAFETY: the IPv4 lookup uses the same name contract.
        let v4_record = unsafe { gethostbyname2(name, AF_INET) };
        if !v4_record.is_null() {
            return unsafe { merge_record(record, v4_record) };
        }
    }
    // SAFETY: the record is the resolver's static hostent.
    unsafe { copy_stub(&mut *record) }
}

/// A single fixed-size block holding a copied hostent.
unsafe fn allocate_copy(stub: &Hostent) -> *mut Hostent {
    let name_len = if stub.h_name.is_null() {
        0
    } else {
        // SAFETY: a NUL-terminated name.
        (unsafe { cstr_len(stub.h_name) }) + 1
    };
    let mut aliases = [ptr::null_mut::<c_char>(); MAXALIASES];
    let mut alias_lengths = [0usize; MAXALIASES];
    let mut alias_count = 0;
    if !stub.h_aliases.is_null() {
        for index in 0..MAXALIASES {
            // SAFETY: the caller's alias array.
            let alias = unsafe { *stub.h_aliases.add(index) };
            if alias.is_null() {
                break;
            }
            // SAFETY: the alias is a NUL-terminated string.
            if unsafe { *alias } != 0 {
                aliases[alias_count] = alias;
                // SAFETY: as above.
                alias_lengths[alias_count] = unsafe { cstr_len(alias) } + 1;
                alias_count += 1;
            }
        }
    }
    let mut addresses = [ptr::null_mut::<c_char>(); MAXADDRS];
    let mut address_count = 0;
    if !stub.h_addr_list.is_null() {
        for index in 0..MAXADDRS {
            // SAFETY: the caller's address array.
            let address = unsafe { *stub.h_addr_list.add(index) };
            if address.is_null() {
                break;
            }
            addresses[address_count] = address;
            address_count += 1;
        }
    }
    let address_len = usize::try_from(stub.h_length.max(0)).unwrap_or(0);
    let stride = align8(address_len.max(1));
    let alias_bytes: usize = alias_lengths[..alias_count].iter().sum();
    let mut offset = core::mem::size_of::<Hostent>();
    let name_at = offset;
    offset = align8(offset + name_len);
    let alias_bytes_at = offset;
    offset = align8(offset + alias_bytes);
    let address_bytes_at = offset;
    offset = align8(offset + address_count * stride);
    let alias_at = offset;
    offset = align8(offset + (alias_count + 1) * core::mem::size_of::<*mut c_char>());
    let address_at = offset;
    let total = align8(offset + (address_count + 1) * core::mem::size_of::<*mut c_char>());
    // SAFETY: one allocation sized for every region above.
    let base = unsafe { malloc(total) }.cast::<u8>();
    if base.is_null() {
        return ptr::null_mut();
    }
    let result = base.cast::<Hostent>();
    // SAFETY: the header is the first region.
    unsafe {
        ptr::write(
            result,
            Hostent {
                h_name: ptr::null_mut(),
                h_aliases: ptr::null_mut(),
                h_addrtype: stub.h_addrtype,
                h_length: stub.h_length,
                h_addr_list: ptr::null_mut(),
            },
        );
    }
    if name_len > 0 {
        // SAFETY: the name region is inside the block.
        unsafe {
            ptr::copy_nonoverlapping(stub.h_name, base.add(name_at).cast(), name_len);
            (*result).h_name = base.add(name_at).cast();
        }
    }
    if !stub.h_aliases.is_null() {
        // SAFETY: both offsets and the alias pointer array were reserved in this allocation.
        let mut cursor = unsafe { base.add(alias_bytes_at) };
        let array = unsafe { base.add(alias_at).cast::<*mut c_char>() };
        for index in 0..alias_count {
            let length = alias_lengths[index];
            // SAFETY: each source string was measured above; its destination and pointer
            // slot lie within the regions included in total.
            unsafe {
                ptr::copy_nonoverlapping(aliases[index], cursor.cast(), length);
                *array.add(index) = cursor.cast();
                cursor = cursor.add(length);
            }
        }
        // SAFETY: alias_count+1 pointer slots were allocated, including the NULL terminator.
        unsafe {
            (*result).h_aliases = array;
            *array.add(alias_count) = ptr::null_mut();
        }
    }
    if !stub.h_addr_list.is_null() {
        // SAFETY: address_at reserves address_count+1 pointer slots in base.
        let array = unsafe { base.add(address_at).cast::<*mut c_char>() };
        for index in 0..address_count {
            // SAFETY: each address region has stride bytes, and index is below address_count.
            let destination = unsafe { base.add(address_bytes_at + index * stride) };
            // SAFETY: resolver records provide address_len readable bytes; stride is at
            // least address_len, and the destination pointer slot is in the array above.
            unsafe {
                ptr::copy_nonoverlapping(addresses[index], destination.cast(), address_len);
                *array.add(index) = destination.cast();
            }
        }
        // SAFETY: the pointer array includes its address_count terminator slot.
        unsafe {
            (*result).h_addr_list = array;
            *array.add(address_count) = ptr::null_mut();
        }
    }
    result
}

/// `_hpcopy` over an already-prepared stub.
unsafe fn copy_stub(stub: &mut Hostent) -> *mut Hostent {
    // SAFETY: the caller provides a live hostent and valid terminated name/address arrays.
    unsafe { allocate_copy(stub) }
}

/// `_hpaddr`: a hostent with one literal address.
unsafe fn one_address(
    af: c_int,
    name: *const c_char,
    address: &[u8],
    errp: *mut c_int,
) -> *mut Hostent {
    let mut list = [ptr::null_mut::<c_char>(); 2];
    list[0] = address.as_ptr().cast_mut().cast();
    let mut stub = Hostent {
        h_name: name.cast_mut(),
        h_aliases: ptr::null_mut(),
        h_addrtype: af,
        h_length: c_int::try_from(address.len()).unwrap_or(0),
        h_addr_list: list.as_mut_ptr(),
    };
    // SAFETY: name follows the caller's C contract; the local terminated list and
    // address slice remain live throughout this synchronous deep copy.
    let result = unsafe { copy_stub(&mut stub) };
    if result.is_null() {
        set_error(errp, HOST_NOT_FOUND);
    }
    result
}

/// `_hpmapv6`: copy an IPv4 hostent with `::ffff:` addresses.
unsafe fn map_record(source: *mut Hostent) -> *mut Hostent {
    // SAFETY: the caller's hostent.
    let record = unsafe { &*source };
    let mut mapped = [[0u8; 16]; MAXADDRS];
    let mut list = [ptr::null_mut::<c_char>(); MAXADDRS + 1];
    let mut count = 0;
    if !record.h_addr_list.is_null() {
        for index in 0..MAXADDRS {
            let address = unsafe { *record.h_addr_list.add(index) };
            if address.is_null() {
                break;
            }
            let mut v4 = [0u8; 4];
            // SAFETY: an IPv4 address is four bytes by the record's h_length.
            unsafe { ptr::copy_nonoverlapping(address.cast::<u8>(), v4.as_mut_ptr(), 4) };
            mapped[index] = map_v4(&v4);
            list[index] = mapped[index].as_mut_ptr().cast();
            count += 1;
        }
    }
    let mut stub = Hostent {
        h_name: record.h_name,
        h_aliases: record.h_aliases,
        h_addrtype: AF_INET6,
        h_length: 16,
        h_addr_list: list.as_mut_ptr(),
    };
    let _ = count;
    // SAFETY: the local mapped addresses and terminated list are live until the
    // deep copy returns; name/aliases remain owned by the resolver record.
    unsafe { allocate_copy(&stub) }
}

/// `_hpmerge`: merge the IPv6 record with the mapped IPv4 record.
unsafe fn merge_record(v6: *mut Hostent, v4: *mut Hostent) -> *mut Hostent {
    // SAFETY: both inputs are non-NULL readable resolver hostents supplied by the caller.
    let first = unsafe { &*v6 };
    let second = unsafe { &*v4 };
    let mut aliases = [ptr::null_mut::<c_char>(); MAXALIASES + 1];
    let mut alias_count = 0;
    for record in [first, second] {
        if record.h_aliases.is_null() {
            continue;
        }
        for index in 0..MAXALIASES {
            // SAFETY: the resolver's alias array is NULL-terminated within MAXALIASES.
            let alias = unsafe { *record.h_aliases.add(index) };
            if alias.is_null() {
                break;
            }
            let mut duplicate = false;
            for existing in aliases.iter().take(alias_count) {
                // SAFETY: both aliases are live NUL-terminated resolver strings.
                if unsafe { ascii_eq_ignore_case(*existing, alias) } {
                    duplicate = true;
                    break;
                }
            }
            if !duplicate && alias_count < MAXALIASES {
                aliases[alias_count] = alias;
                alias_count += 1;
            }
        }
    }
    let mut mapped = [[0u8; 16]; MAXADDRS];
    let mut list = [ptr::null_mut::<c_char>(); MAXADDRS + 1];
    let mut count = 0;
    if !first.h_addr_list.is_null() {
        for index in 0..MAXADDRS {
            // SAFETY: the first resolver address list is NULL-terminated within MAXADDRS.
            let address = unsafe { *first.h_addr_list.add(index) };
            if address.is_null() {
                break;
            }
            list[count] = address;
            count += 1;
        }
    }
    if !second.h_addr_list.is_null() {
        for index in 0..MAXADDRS.saturating_sub(count) {
            // SAFETY: the second resolver address list is NULL-terminated within MAXADDRS.
            let address = unsafe { *second.h_addr_list.add(index) };
            if address.is_null() {
                break;
            }
            let mut v4 = [0u8; 4];
            // SAFETY: the AF_INET resolver record provides four readable address bytes.
            unsafe { ptr::copy_nonoverlapping(address.cast::<u8>(), v4.as_mut_ptr(), 4) };
            mapped[index] = map_v4(&v4);
            list[count] = mapped[index].as_mut_ptr().cast();
            count += 1;
        }
    }
    let stub = Hostent {
        h_name: if first.h_name.is_null() {
            second.h_name
        } else {
            first.h_name
        },
        h_aliases: if alias_count > 0 {
            aliases.as_mut_ptr()
        } else {
            ptr::null_mut()
        },
        h_addrtype: AF_INET6,
        h_length: 16,
        h_addr_list: list.as_mut_ptr(),
    };
    // SAFETY: resolver strings and local terminated arrays stay live for the deep copy.
    unsafe { allocate_copy(&stub) }
}

unsafe fn ascii_eq_ignore_case(left: *const c_char, right: *const c_char) -> bool {
    let mut index = 0;
    loop {
        // SAFETY: the caller provides two readable NUL-terminated aliases; each
        // iteration advances only after both current bytes were nonzero.
        let a = (unsafe { *left.add(index) } as u8).to_ascii_lowercase();
        let b = (unsafe { *right.add(index) } as u8).to_ascii_lowercase();
        if a != b {
            return false;
        }
        if a == 0 {
            return true;
        }
        index += 1;
    }
}

#[cfg(test)]
#[path = "getipnodebyname_ut.rs"]
mod tests;
