# Installed locale data
<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

This tree is installed by the `0.1.0-ufs` profile at `/usr/share/locale`. Each locale directory
holds one file per category; `raven-libc-locale`'s loader rejects any file without the
`# RavLocale 1 <CATEGORY> <name>` header or with a value count that does not match the category.

## Source and licence

| Category | Source | Terms |
|---|---|---|
| LC_CTYPE | NetBSD `share/locale/ctype/en_US.UTF-8.src` (`codeset` and multibyte width) | Unicode data file terms |
| LC_NUMERIC | NetBSD `share/locale/numeric/en_US.UTF-8.src` | Unicode data file terms |
| LC_TIME | NetBSD `share/locale/time/en_US.UTF-8.src` | Unicode data file terms |
| LC_MONETARY | NetBSD `share/locale/monetary/en_US.UTF-8.src` | Unicode data file terms |
| LC_MESSAGES | NetBSD `share/locale/messages/en_US.UTF-8.src` | Unicode data file terms |
| LC_COLLATE | Unicode CLDR root collation for Latin (primary `a..z`, case level `a<A`) | Unicode data file terms |

NetBSD revision `36eddebcc36cb0775aa2962005b9c05419a6ff01` (see
`ravenbsd-resources/netbsd/share/locale`). The values are taken from the `en_US.UTF-8.src`
files; the NetBSD comment blocks are not installed, and the original Unicode copyright and
permission notice applies to the derived values:

```
Copyright (c) 1991-2021 Unicode, Inc. All rights reserved.
Distributed under the Terms of Use in https://www.unicode.org/copyright.html.
```

The collation line is a bounded ASCII Latin table, not the full Unicode Collation Algorithm and
not a POSIX locale-matrix claim. Other locales are not installed by this profile.
