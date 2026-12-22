// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the platd capability plan.

use alloc::format;
use alloc::string::ToString;

use super::*;

fn valid() -> [&'static str; 3] {
    ["mailbox=3:64", "gpio=4:180", "dma=5:256"]
}

#[test]
fn aux_resource_requires_an_exclusive_window_and_irq_pair() {
    let base = [
        "mailbox=3:64",
        "gpio=4:240",
        "dma=5:256",
        "pi4-pins=aux",
        "bt-shutdown=0:0",
    ];
    let mut args = base.to_vec();
    args.extend(["aux=6:128", "aux-irq=7"]);
    assert_eq!(parse(&args).unwrap().aux.unwrap().irq, 7);
    assert_eq!(
        parse(&args).unwrap().aux.unwrap().registers,
        Window {
            handle: 6,
            len: 128
        }
    );
    for bad in ["aux-irq=5", "aux-irq=6", "aux-irq=2", "aux-irq=7:1"] {
        args[6] = bad;
        assert!(parse(&args).is_err());
    }
    assert!(parse(&args[..6]).is_err());
    args[6] = "aux-irq=7";
    args[5] = "aux=6:127";
    assert!(parse(&args).is_err());
    args[5] = "aux=6:128";
    args[4] = "bar=0";
    assert!(parse(&args).is_err());
}

#[test]
fn bluetooth_shutdown_needs_authorized_aux_pins_and_preserves_line_and_polarity() {
    let mut args = [
        "mailbox=3:64",
        "gpio=4:240",
        "dma=5:256",
        "pi4-pins=aux",
        "bt-shutdown=2:1",
    ];
    let shutdown = parse(&args).unwrap().shutdown.unwrap();
    assert_eq!((shutdown.offset(), shutdown.flags()), (2, 1));
    args[3] = "pi4-pins=sdio";
    assert!(parse(&args).is_err());
    args[3] = "pi4-pins=both";
    assert!(parse(&args).is_ok());
    for bad in [
        "bt-shutdown=8:1",
        "bt-shutdown=2:2",
        "bt-shutdown=2:1:0",
        "bt-shutdown=2",
    ] {
        args[4] = bad;
        assert!(parse(&args).is_err());
    }
    args[4] = "bt-shutdown=2:0";
    assert_eq!(parse(&args).unwrap().shutdown.unwrap().flags(), 0);
    assert!(parse(&[args[0], args[1], args[2], args[3], args[4], args[4]]).is_err());
}

#[test]
fn pi4_pins_require_the_extended_bcm2711_window() {
    for mode in ["pi4-pins=both", "pi4-pins=aux", "pi4-pins=sdio"] {
        assert!(parse(&["mailbox=3:64", "gpio=4:180", "dma=5:256", mode]).is_err());
        assert!(parse(&["mailbox=3:64", "gpio=4:240", "dma=5:256", mode]).is_ok());
        assert!(parse(&["mailbox=3:64", "gpio=4:240", "dma=5:256", mode, mode]).is_err());
    }
    assert!(parse(&["mailbox=3:64", "gpio=4:240", "dma=5:256", "pi4-pins=all"]).is_err());
}

#[test]
fn hardware_plan_does_not_require_the_kernel_rng_window() {
    let plan = parse(&valid()).expect("plan");
    assert_eq!(
        plan.mailbox,
        Window {
            handle: 3,
            len: MAILBOX_LEN
        }
    );
    assert_eq!(
        plan.gpio,
        Window {
            handle: 4,
            len: GPIO_LEN
        }
    );
    assert_eq!(
        plan.dma,
        Window {
            handle: 5,
            len: DMA_LEN
        }
    );
}

#[test]
fn ignores_the_p8_launcher_and_fake_tokens() {
    let plan = parse(&[
        "bar=0",
        "bar_size=65536",
        "bar_offset=2176",
        "dma=1048576",
        "irq=189",
        "fake",
        "mailbox=3:64",
        "gpio=4:180",
        "dma=5:256",
    ])
    .expect("plan");
    assert_eq!(plan.dma.handle, 5);
    assert_eq!(plan.dma.len, DMA_LEN);
    assert_eq!(plan.mailbox_offset, 2176);
}

#[test]
fn rejects_each_missing_window() {
    let cases = [("mailbox", 0), ("gpio", 1), ("dma", 2)];
    for (name, index) in cases {
        let mut args = valid().to_vec();
        args.remove(index);
        let error = parse(&args).expect_err("missing window");
        assert_eq!(error, ResourceError::Missing(name));
    }
}

#[test]
fn rejects_short_windows() {
    let plan = [
        ("mailbox=3:63", "mailbox", 63, MAILBOX_LEN),
        ("gpio=4:179", "gpio", 179, GPIO_LEN),
        ("dma=5:255", "dma", 255, DMA_LEN),
    ];
    for (replacement, name, len, minimum) in plan {
        let mut args = valid();
        let slot = match name {
            "mailbox" => 0,
            "gpio" => 1,
            _ => 2,
        };
        args[slot] = replacement;
        assert_eq!(
            parse(&args).expect_err("short window"),
            ResourceError::ShortWindow { name, len, minimum }
        );
    }
}

#[test]
fn rejects_duplicate_handles() {
    assert_eq!(
        parse(&["mailbox=3:64", "gpio=3:180", "dma=5:256"]).expect_err("duplicate"),
        ResourceError::DuplicateHandle(3)
    );
}

#[test]
fn rejects_reserved_handles() {
    for handle in 0..FIRST_GRANTED_HANDLE {
        let value = format!("mailbox={handle}:64");
        let args = [value.as_str(), "gpio=4:180", "dma=5:256"];
        assert_eq!(
            parse(&args).expect_err("reserved"),
            ResourceError::ReservedHandle(handle)
        );
    }
}

#[test]
fn rejects_unknown_arguments() {
    assert_eq!(
        parse(&["mailbox=3:64", "gpio=4:180", "dma=5:256", "clock=12",]).expect_err("unknown"),
        ResourceError::Unknown("clock=12".to_string())
    );
}

#[test]
fn rejects_malformed_values() {
    let cases = [
        ("mailbox=3", 0),
        ("mailbox=x:64", 0),
        ("mailbox=3:x", 0),
        ("dma=5:0", 2),
    ];
    for (value, slot) in cases {
        let mut args = valid();
        args[slot] = value;
        assert!(
            matches!(parse(&args), Err(ResourceError::BadArgument(_))),
            "{value} was accepted"
        );
    }
}
