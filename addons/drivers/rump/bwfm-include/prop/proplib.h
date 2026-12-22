/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_PROP_PROPLIB_H_
#define _RUMP_BWFM_PROP_PROPLIB_H_

#include_next <prop/proplib.h>

bool prop_dictionary_get_string(prop_dictionary_t, const char *, const char **);

#endif /* _RUMP_BWFM_PROP_PROPLIB_H_ */
