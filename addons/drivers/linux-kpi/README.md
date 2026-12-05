# Linux KPI userland host (P4-KPI)

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

This add-on runs an unmodified upstream Linux network driver as a separate
userland process. It is not a kernel module loader and it contains no Linux
kernel code in the base system. The driver source comes from the read-only
`ravenbsd-resources/linux` checkout at build time and stays GPL-2.0; the host
process is GPL-2.0 because it links that source. The KPI shim and the host
entry point are RavenBSD BSD-3-Clause code.

The proof driver is `drivers/net/ethernet/intel/e1000` at Linux
`adc218676eef25575469234709c2d87185ca223a` (the donor `donors.lock` revision).
The build copies the four upstream `.c` files and their headers into
`build/linux-kpi/src/e1000`, records their SHA-256 sums in
`build/linux-kpi/source.sha256`, and compiles them unchanged. A source patch to
the driver would be a host-glue diff; there is none.

## Boundary

- The driver is a separate process; it has no link dependency on the BSD-3
  base and is not installed in the base image.
- `devd` matches the QEMU `e1000` function and transfers BAR0, the PCI
  configuration page, a DMA buffer and the legacy IRQ.
- The host opens extra `pci:/<bb:ss.f>/dma` windows through `pcid` for the
  256-entry RX ring; each window is a real 64 KiB device-visible DMA buffer.
- No `.ko`, no kernel C, no Rust rewrite of the driver.

## Linux KPI subset

The shim implements the API the e1000 probe, open, interrupt, NAPI and TX/RX
paths call:

- PCI: `pci_register_driver`, `pci_enable_device*`, `pci_request_selected_regions`,
  `pci_ioremap_bar`/`ioremap`, `pci_read_config_word`, resource query, PCI-X
  MMRBC helpers;
- DMA: `dma_alloc_coherent`, `dma_free_coherent`, `dma_map_single`,
  `dma_map_page`, `dma_unmap_*`, `dma_sync_single_for_*`, mask helpers;
- IRQ: `request_irq`, `free_irq`, enable/disable/synchronize;
- netdev: `alloc_etherdev`, `register_netdev`, carrier/queue helpers,
  `netif_napi_add`, NAPI schedule/complete, `netdev_alloc_skb`/`napi_alloc_skb`,
  `napi_build_skb`, `eth_type_trans`, GRO receive;
- memory, list, atomic, spinlock, mutex, timer, workqueue, delay, byte-order,
  bit operations, ethtool and MII declarations used by the source.

The API shapes follow the FreeBSD `sys/compat/linuxkpi` reference
(`freebsd` donor `133344405f532bd54ff3629a77d4c4e062f01fdb`) and the Linux
driver contract; the implementation maps them to Raven's
`MAP`/`DMA_INFO`/`IRQ_WAIT`/`IRQ_ACK` driver handles.

## Build and run

```sh
sh addons/drivers/linux-kpi/build.sh
python3 tests/linux-kpi/run.py --accel tcg
```

`build.sh` prints the exact compile and link line and the host SHA-256.
`run.py` runs the `linux-kpi` qtest, which boots the `devd-test` profile with
QEMU's e1000 at PCI `00:04.0`, probes the device, sends one ARP request and
asserts the received reply on the serial console.
