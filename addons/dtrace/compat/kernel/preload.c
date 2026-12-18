/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/systm.h>
#include "preload.h"

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_preload_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, boot_file) +
	    sizeof(api->boot_file))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

static int
hex_digit(uint8_t digit)
{
	if (digit >= '0' && digit <= '9')
		return digit - '0';
	if (digit >= 'a' && digit <= 'f')
		return digit - 'a' + 10;
	if (digit >= 'A' && digit <= 'F')
		return digit - 'A' + 10;
	return -1;
}

int
raven_dtrace_dof_hex(const char *name, struct raven_dtrace_hex *out)
{
	const char path[] = "/boot/dtrace.dof";
	struct raven_module_boot_file file;
	int error = kernel_api->boot_file(path, sizeof (path) - 1, &file);
	if (error != 0)
		return error;

	size_t key_size = 0;
	while (name[key_size] != '\0')
		key_size++;
	const uint8_t *data = file.data;
	const uint8_t *end = data + file.size;
	while (data != end) {
		const uint8_t *eol = data;
		while (eol != end && *eol != '\n')
			eol++;
		size_t line_size = (size_t)(eol - data);
		if (key_size < line_size && data[key_size] == '=' &&
		    bcmp(data, name, key_size) == 0) {
			const uint8_t *digits = data + key_size + 1;
			size_t size = (size_t)(eol - digits);
			if (eol == end || size == 0 || size % 2 != 0)
				return EINVAL;
			for (size_t i = 0; i < size; i++) {
				if (hex_digit(digits[i]) < 0)
					return EINVAL;
			}
			*out = (struct raven_dtrace_hex) { digits, size / 2 };
			return 0;
		}
		if (eol == end)
			break;
		data = eol + 1;
	}
	return ENOENT;
}

int
raven_dtrace_hex_decode(const struct raven_dtrace_hex *property, void *buffer, size_t size)
{
	if (size > property->bytes)
		return EINVAL;
	const uint8_t *digits = property->digits;
	uint8_t *output = buffer;
	for (size_t i = 0; i < size; i++, digits += 2)
		output[i] = (uint8_t)(hex_digit(digits[0]) * 16 + hex_digit(digits[1]));
	return 0;
}
