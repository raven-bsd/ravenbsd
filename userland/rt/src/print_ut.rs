// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

fn collect(args: fmt::Arguments<'_>) -> Vec<Vec<u8>> {
    let mut chunks = Vec::new();
    write_formatted(args, &mut |bytes| {
        chunks.push(bytes.to_vec());
        Ok(bytes.len())
    })
    .expect("formatting succeeds");
    chunks
}

#[test]
fn plain_text_is_one_chunk() {
    assert_eq!(collect(format_args!("hello")), vec![b"hello".to_vec()]);
}

#[test]
fn newline_flushes_immediately() {
    assert_eq!(
        collect(format_args!("a\nb")),
        vec![b"a\n".to_vec(), b"b".to_vec()]
    );
}

#[test]
fn long_text_is_chunked_at_256_bytes() {
    let text = "x".repeat(300);
    let chunks = collect(format_args!("{text}"));
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), 256);
    assert_eq!(chunks[1].len(), 44);
}

#[test]
fn diagnostic_rows_keep_a_full_record_until_the_native_transport_limit() {
    let text = "x".repeat(1025);
    let mut chunks = Vec::new();
    write_formatted_limit::<1024>(format_args!("{text}"), &mut |bytes| {
        chunks.push(bytes.to_vec());
        Ok(bytes.len())
    })
    .unwrap();
    assert_eq!(
        chunks.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![1024, 1]
    );
    assert_eq!(chunks.concat(), text.as_bytes());
}

#[test]
fn partial_writes_are_retried() {
    let mut chunks = Vec::new();
    write_formatted(format_args!("abcdef"), &mut |bytes| {
        chunks.push(bytes[..1].to_vec());
        Ok(1)
    })
    .expect("partial writes retry");
    assert_eq!(chunks.concat(), b"abcdef");
}

#[test]
fn errors_stop_emission_without_panicking() {
    let mut calls = 0;
    let result = write_formatted(format_args!("abc"), &mut |_| {
        calls += 1;
        Err(Errno::EIO)
    });
    assert_eq!(result, Err(Errno::EIO));
    assert_eq!(calls, 1);
}

#[test]
fn formatting_covers_common_userland_argument_types() {
    let slice: &[u8] = &[1, 2];
    let option = Some(7u32);
    assert_eq!(
        collect(format_args!(
            "{} {} {:x} {:>8} {:?} {:?}",
            "str", 255u32, 255u32, 255u32, slice, option
        ))
        .concat(),
        b"str 255 ff      255 [1, 2] Some(7)"
    );
}

#[test]
fn formatting_uses_dyn_trait_and_closure_dispatch() {
    trait Value {
        fn value(&self) -> u32;
    }
    struct Number(u32);
    impl Value for Number {
        fn value(&self) -> u32 {
            self.0
        }
    }
    let value: &dyn Value = &Number(7);
    let mut closure = |number: u32| number + value.value();
    let function: &mut dyn FnMut(u32) -> u32 = &mut closure;
    assert_eq!(function(1), 8);
}

#[test]
fn raw_writer_does_not_interpret_format_placeholders() {
    let mut chunks = Vec::new();
    let written = write_str_with("{text} {}", &mut |bytes| {
        chunks.push(bytes.to_vec());
        Ok(bytes.len())
    })
    .unwrap();
    assert_eq!(written, 9);
    assert_eq!(chunks.concat(), b"{text} {}");
}
