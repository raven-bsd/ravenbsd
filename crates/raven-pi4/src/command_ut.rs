// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for command selection and the SDHCI command/transfer-mode encoding.

use super::*;

#[test]
fn command_indices_and_application_commands_are_typed() {
    assert_eq!(SdCommand::Cmd0.number(), 0);
    assert_eq!(SdCommand::Cmd8.number(), 8);
    assert_eq!(SdCommand::Cmd55.number(), 55);
    assert_eq!(SdCommand::Acmd41.number(), 41);
    assert_eq!(SdCommand::Acmd6.number(), 6);
    assert!(!SdCommand::Cmd55.is_app());
    assert!(SdCommand::Acmd41.is_app());
    assert!(SdCommand::Cmd18.multi_block());
    assert!(!SdCommand::Cmd17.multi_block());
    assert_eq!(SdCommand::Acmd41.name(), "ACMD41");
}

#[test]
fn response_kinds_match_the_command() {
    assert_eq!(SdCommand::Cmd0.response(), ResponseKind::None);
    assert_eq!(SdCommand::Cmd2.response(), ResponseKind::R2);
    assert_eq!(SdCommand::Cmd8.response(), ResponseKind::R7);
    assert_eq!(SdCommand::Acmd41.response(), ResponseKind::R3);
    assert_eq!(SdCommand::Cmd3.response(), ResponseKind::R6);
    assert_eq!(SdCommand::Cmd7.response(), ResponseKind::R1b);
    assert_eq!(SdCommand::Cmd17.response(), ResponseKind::R1);
}

#[test]
fn no_data_commands_encode_the_index_response_and_crc_bits() {
    let encode = |command, argument| {
        Command::new(command, argument)
            .encode(None)
            .expect("command encodes")
            .command
    };
    assert_eq!(encode(SdCommand::Cmd0, 0), 0x0000);
    assert_eq!(encode(SdCommand::Cmd8, 0x1aa), 0x081a);
    assert_eq!(encode(SdCommand::Cmd2, 0), 0x0209);
    assert_eq!(encode(SdCommand::Cmd3, 0), 0x031a);
    assert_eq!(encode(SdCommand::Cmd7, 0x1234_0000), 0x071b);
    assert_eq!(encode(SdCommand::Cmd9, 0x1234_0000), 0x0909);
    assert_eq!(encode(SdCommand::Cmd55, 0), 0x371a);
    assert_eq!(encode(SdCommand::Acmd6, 2), 0x061a);
    assert_eq!(encode(SdCommand::Acmd41, 0x40ff_8000), 0x2902);
}

#[test]
fn read_commands_set_the_data_present_and_read_bits() {
    let transfer = DataTransfer::new(512, 1, DataDirection::Read).expect("valid transfer");
    let encoded = Command::new(SdCommand::Cmd17, 0x20)
        .encode(Some(transfer))
        .expect("command encodes");
    assert!(encoded.data_present());
    assert_eq!(encoded.command, 0x113a);
    assert_eq!(encoded.transfer_mode, 0x12);
    assert_eq!(encoded.block_size, 512);
    assert_eq!(encoded.block_count, 1);

    let transfer = DataTransfer::new(512, 4, DataDirection::Read)
        .expect("valid transfer")
        .with_auto_cmd12();
    let encoded = Command::new(SdCommand::Cmd18, 0x40)
        .encode(Some(transfer))
        .expect("command encodes");
    assert_eq!(encoded.command, 0x123a);
    assert_eq!(encoded.transfer_mode, 0x36);
    assert_eq!(encoded.block_count, 4);
}

#[test]
fn write_commands_encode_single_and_multi_block_modes() {
    let transfer = DataTransfer::new(512, 1, DataDirection::Write).expect("valid transfer");
    let encoded = Command::new(SdCommand::Cmd24, 0x60)
        .encode(Some(transfer))
        .expect("command encodes");
    assert_eq!(encoded.command, 0x183a);
    assert_eq!(encoded.transfer_mode, 0x02);

    let transfer = DataTransfer::new(512, 2, DataDirection::Write)
        .expect("valid transfer")
        .with_dma();
    let encoded = Command::new(SdCommand::Cmd25, 0x80)
        .encode(Some(transfer))
        .expect("command encodes");
    assert_eq!(encoded.command, 0x193a);
    assert_eq!(encoded.transfer_mode, 0x23);
    assert_eq!(encoded.block_count, 2);
}

// Donor oracle: FreeBSD `sys/dev/sdhci/sdhci.c` `sdhci_start_command()` and
// `sdhci_set_transfer_mode()` (revision 133344405f532bd54ff3629a77d4c4e062f01fdb, BSD-2-Clause)
// and NetBSD `sys/dev/sdmmc/sdhc.c` `sdhc_start_command()` (revision
// 36eddebcc36cb0775aa2962005b9c05419a6ff01, BSD-2-Clause) set `SDHCI_CMD_INDEX` for every
// response with index checking (R1/R1b/R6/R7), set `SDHCI_TRNS_BLK_CNT_EN` for every command
// with data, and set `SDHCI_TRNS_MULTI` only when more than one block is requested.
#[test]
fn donor_sdhci_command_and_transfer_mode_bits_are_encoded() {
    let no_data = |command, argument| {
        Command::new(command, argument)
            .encode(None)
            .expect("command encodes")
    };
    assert_eq!(no_data(SdCommand::Cmd8, 0x1aa).command, 0x081a);
    assert_eq!(no_data(SdCommand::Cmd3, 0).command, 0x031a);
    assert_eq!(no_data(SdCommand::Cmd7, 0x1234_0000).command, 0x071b);
    assert_eq!(no_data(SdCommand::Cmd55, 0).command, 0x371a);
    assert_eq!(no_data(SdCommand::Acmd6, 2).command, 0x061a);
    assert_eq!(no_data(SdCommand::Cmd16, 512).command, 0x101a);
    assert_eq!(no_data(SdCommand::Cmd12, 0).command, 0x0c1b);
    // R2 has no index check, R3 has neither CRC nor index check.
    assert_eq!(no_data(SdCommand::Cmd2, 0).command, 0x0209);
    assert_eq!(no_data(SdCommand::Acmd41, 0x40ff_8000).command, 0x2902);

    let single = DataTransfer::new(512, 1, DataDirection::Read).expect("single read");
    let encoded = Command::new(SdCommand::Cmd17, 0x20)
        .encode(Some(single))
        .expect("single read encodes");
    assert_eq!(encoded.command, 0x113a);
    assert_eq!(encoded.transfer_mode, 0x12);

    // FreeBSD `sdhci_set_transfer_mode()` also sets MULTI when the transfer length exceeds one
    // 512-byte block; the EMMC2 permits a 1024-byte block size.
    let wide = DataTransfer::new(1024, 1, DataDirection::Read).expect("wide read");
    let encoded = Command::new(SdCommand::Cmd17, 0x20)
        .encode(Some(wide))
        .expect("wide read encodes");
    assert_eq!(encoded.transfer_mode, 0x32);

    let multi = DataTransfer::new(512, 4, DataDirection::Read)
        .expect("multi read")
        .with_auto_cmd12();
    let encoded = Command::new(SdCommand::Cmd18, 0x40)
        .encode(Some(multi))
        .expect("multi read encodes");
    assert_eq!(encoded.command, 0x123a);
    assert_eq!(encoded.transfer_mode, 0x36);

    let single = DataTransfer::new(512, 1, DataDirection::Write).expect("single write");
    let encoded = Command::new(SdCommand::Cmd24, 0x60)
        .encode(Some(single))
        .expect("single write encodes");
    assert_eq!(encoded.command, 0x183a);
    assert_eq!(encoded.transfer_mode, 0x02);

    let multi = DataTransfer::new(512, 2, DataDirection::Write)
        .expect("multi write")
        .with_auto_cmd12()
        .with_dma();
    let encoded = Command::new(SdCommand::Cmd25, 0x80)
        .encode(Some(multi))
        .expect("multi write encodes");
    assert_eq!(encoded.command, 0x193a);
    assert_eq!(encoded.transfer_mode, 0x27);
}

#[test]
fn function_switch_reads_use_cmd6_not_acmd6() {
    let transfer = DataTransfer::new(64, 1, DataDirection::Read).expect("valid transfer");
    let encoded = Command::new(SdCommand::Cmd6, 0x00ff_fff1)
        .encode(Some(transfer))
        .expect("command encodes");
    assert_eq!(encoded.command, 0x063a);
    assert_eq!(encoded.block_size, 64);
    assert_eq!(
        Command::new(SdCommand::Acmd6, 2)
            .encode(None)
            .expect("acmd6 encodes")
            .command,
        0x061a
    );
}

#[test]
fn malformed_transfers_are_rejected_before_the_register_write() {
    assert_eq!(
        DataTransfer::new(0, 1, DataDirection::Read),
        Err(CommandError::BlockSize { value: 0 })
    );
    assert_eq!(
        DataTransfer::new(1025, 1, DataDirection::Read),
        Err(CommandError::BlockSize { value: 1025 })
    );
    assert_eq!(
        DataTransfer::new(512, 0, DataDirection::Read),
        Err(CommandError::BlockCount { value: 0 })
    );
    assert_eq!(
        DataTransfer::new(512, 513, DataDirection::Read),
        Err(CommandError::BlockCount { value: 513 })
    );
}

#[test]
fn the_transfer_direction_must_match_the_command() {
    let transfer = DataTransfer::new(512, 1, DataDirection::Write).expect("valid transfer");
    assert_eq!(
        Command::new(SdCommand::Cmd17, 0).encode(Some(transfer)),
        Err(CommandError::DirectionMismatch {
            expected: DataDirection::Read,
            got: DataDirection::Write,
        })
    );
}

#[test]
fn data_is_exactly_present_when_the_command_requires_it() {
    let transfer = DataTransfer::new(512, 1, DataDirection::Read).expect("valid transfer");
    assert_eq!(
        Command::new(SdCommand::Cmd55, 0).encode(Some(transfer)),
        Err(CommandError::DataNotExpected)
    );
    assert_eq!(
        Command::new(SdCommand::Cmd17, 0).encode(None),
        Err(CommandError::MissingData)
    );
}
