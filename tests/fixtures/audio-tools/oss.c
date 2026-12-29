/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/soundcard.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    printf("oss: line %d errno %d\n", __LINE__, errno); return 1; \
} } while (0)

int main(void) {
    int fd = open("/dev/dsp", O_WRONLY);
    CHECK(fd >= 0);
    int fmt = 0, stereo = 1, rate = 44100, block = 0;
    CHECK(ioctl(fd, SNDCTL_DSP_RESET) == 0);
    CHECK(ioctl(fd, SNDCTL_DSP_GETFMTS, &fmt) == 0 && fmt == AFMT_S16_NE);
    CHECK(ioctl(fd, SNDCTL_DSP_SETFMT, &fmt) == 0 && fmt == AFMT_S16_NE);
    CHECK(ioctl(fd, SNDCTL_DSP_STEREO, &stereo) == 0 && stereo == 1);
    CHECK(ioctl(fd, SNDCTL_DSP_SPEED, &rate) == 0 && rate == 44100);
    CHECK(ioctl(fd, SNDCTL_DSP_GETBLKSIZE, &block) == 0 && block > 0);
    CHECK(ioctl(fd, _IO('P', 99)) == -1 && errno == ENOTTY);
    short samples[900] = {1000, -1000};
    CHECK(write(fd, samples, sizeof(samples)) == sizeof(samples));
    CHECK(ioctl(fd, SNDCTL_DSP_SYNC) == 0);
    CHECK(close(fd) == 0);
    fd = open("/dev/mixer", O_RDWR);
    CHECK(fd >= 0);
    const unsigned char preview[] = {'P', 57, 0, 80, 81};
    CHECK(write(fd, preview, sizeof(preview)) == sizeof(preview));
    int probe = open("/dev/mixer", O_RDONLY);
    unsigned char status[5];
    CHECK(probe >= 0 && read(probe, status, sizeof(status)) == sizeof(status));
    CHECK(status[0] == 57 && status[1] == 0 && status[2] == 80 && status[3] == 81);
    CHECK(close(probe) == 0);
    int pair = 0x2850;
    CHECK(ioctl(fd, SOUND_MIXER_WRITE_VOLUME, &pair) == 0 && pair == 0x2850);
    int level = 0x2828;
    CHECK(ioctl(fd, SOUND_MIXER_WRITE_VOLUME, &level) == 0);
    level = 0;
    CHECK(ioctl(fd, SOUND_MIXER_READ_VOLUME, &level) == 0 && level == 0x2828);
    CHECK(close(fd) == 0);
    puts("oss: ok");
    return 0;
}
