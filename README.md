<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# RavenBSD

**An independent BSD-family operating system built around a Rust microkernel.**

RavenBSD brings the familiar Unix command line and the BSD tradition of a
unified base system to a new kernel architecture. The kernel, system services,
shell and administration tools are developed together and built from one
source tree.

[RavenBSD.org](https://ravenbsd.org/) · [Get RavenBSD](https://ravenbsd.org/get/) · [Handbook](https://ravenbsd.org/books/handbook/) · [Technical reference](https://ravenbsd.org/books/reference/) · [SDK](https://ravenbsd.org/books/sdk/)

## At the console

Work in the [brush shell](https://ravenbsd.org/books/handbook/using-the-shell/) with familiar Unix utilities, or open **Raven Setup**
to manage the system through a keyboard-driven interface. Preview a configuration
change before applying it, then use **rtop** to see how individual processes
use CPU and memory alongside disk and network activity.

| Raven Setup · System configuration | rtop · System monitor |
|:---:|:---:|
| [![Raven Setup console preview showing theme selection](docs/previews/fb-console/raven-setup-1024x600.png)](https://ravenbsd.org/books/raven-setup/) | [![rtop console preview showing processes and resource usage](docs/previews/fb-console/rtop-1024x600.png)](https://ravenbsd.org/books/tutorials/rtop-kstat-and-observe/) |

## Inside RavenBSD

**A small kernel with a clear role.** The [microkernel](https://ravenbsd.org/books/reference/kernel-and-scheduling/) manages
threads, memory and communication. Filesystems, networking and many device
drivers run in [separate userspace processes](https://ravenbsd.org/books/reference/system-model/), limiting
the impact a fault in one component can have on the rest of the system.

**Explicit access to resources.** RavenBSD uses [capabilities](https://ravenbsd.org/books/reference/ipc/) to control what
each process can do. A service can share access to a single resource and
specify the operations the recipient may perform.

**Unix tools and UFS2.** RavenBSD pairs a POSIX-style C library
written in Rust with the brush shell and uutils.
On Raspberry Pi 4, a single SD card image combines the boot firmware with a
journaled [UFS2 root filesystem](https://ravenbsd.org/books/handbook/filesystems/).

## Explore RavenBSD

RavenBSD 0.1.0 is a [development preview](https://ravenbsd.org/news/first-development-preview/).

- **Raspberry Pi 4** — Follow the [setup guide](https://ravenbsd.org/books/tutorials/raspberry-pi-4-setup/)
  to prepare an SD card and boot your board.
- **QEMU** — [Boot RavenBSD in a virtual machine](https://ravenbsd.org/books/handbook/getting-started/)
  and explore the shell in [your first session](https://ravenbsd.org/books/tutorials/first-session/).
- **Development** — [Build RavenBSD from source](https://ravenbsd.org/books/handbook/building/)
  or [write an application with the SDK](https://ravenbsd.org/books/sdk/building-an-application/).

## Licence

The RavenBSD base system uses the BSD 3-Clause licence. See
[Provenance and scope](https://ravenbsd.org/books/reference/provenance-and-limits/)
for third-party licences and notices.

The checkout includes Pi 4 radio firmware even when the selected image omits
it. Read `proprietary/firmware/cypress/LICENSE` before downloading, installing
or using the firmware.
