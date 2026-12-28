/* SPDX-License-Identifier: BSD-2-Clause
 * OSS playback subset, NetBSD lib/libossaudio/soundcard.h rev 1.34.
 * Copyright (c) 1997, 2020 The NetBSD Foundation, Inc.
 * All rights reserved.
 *
 * This code is derived from software contributed to The NetBSD Foundation
 * by Lennart Augustsson and Nia Alarie.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 * 1. Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 * 2. Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in the
 *    documentation and/or other materials provided with the distribution.
 *
 * THIS SOFTWARE IS PROVIDED BY THE NETBSD FOUNDATION, INC. AND CONTRIBUTORS
 * ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
 * TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
 * PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION OR CONTRIBUTORS
 * BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
 * CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
 * SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
 * INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
 * CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
 * ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
 * POSSIBILITY OF SUCH DAMAGE.
 */
#ifndef _SYS_SOUNDCARD_H
#define _SYS_SOUNDCARD_H
#include <sys/ioctl.h>
#define SNDCTL_DSP_RESET      _IO('P', 0)
#define SNDCTL_DSP_SYNC       _IO('P', 1)
#define SNDCTL_DSP_SPEED      _IOWR('P', 2, int)
#define SNDCTL_DSP_STEREO     _IOWR('P', 3, int)
#define SNDCTL_DSP_GETBLKSIZE _IOWR('P', 4, int)
#define SNDCTL_DSP_SETFMT     _IOWR('P', 5, int)
#define SNDCTL_DSP_CHANNELS   _IOWR('P', 6, int)
#define SNDCTL_DSP_GETFMTS    _IOR('P', 11, int)
#define AFMT_QUERY 0
#define AFMT_MU_LAW 1
#define AFMT_A_LAW 2
#define AFMT_U8 8
#define AFMT_S16_LE 16
#define AFMT_S16_BE 32
#define AFMT_S8 64
#define AFMT_U16_LE 128
#define AFMT_U16_BE 256
#define AFMT_S16_NE AFMT_S16_LE
#define AFMT_U16_NE AFMT_U16_LE
#define SOUND_MIXER_VOLUME 0
#define SOUND_MIXER_PCM 4
#define SOUND_MIXER_DEVMASK 0xfe
#define SOUND_MASK_VOLUME (1 << SOUND_MIXER_VOLUME)
#define SOUND_MASK_PCM (1 << SOUND_MIXER_PCM)
#define MIXER_READ(dev) _IOR('M', dev, int)
#define MIXER_WRITE(dev) _IOWR('M', dev, int)
#define SOUND_MIXER_READ_VOLUME MIXER_READ(SOUND_MIXER_VOLUME)
#define SOUND_MIXER_WRITE_VOLUME MIXER_WRITE(SOUND_MIXER_VOLUME)
#define SOUND_MIXER_READ_DEVMASK MIXER_READ(SOUND_MIXER_DEVMASK)
#define SOUND_MIXER_WRITE_PCM MIXER_WRITE(SOUND_MIXER_PCM)
#endif
